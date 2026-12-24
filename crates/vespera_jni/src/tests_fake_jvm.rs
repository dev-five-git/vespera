//! A strict fake JVM for the unit tests: the JNI function tables implemented
//! in Rust, so the exported `Java_...` symbols run without Java.
//!
//! * **Strict** like `-Xcheck:jni`: a call made with an exception pending, a
//!   deleted / foreign / wrong-kind reference, an env used off its thread or
//!   a region outside its array is recorded ([`take_violations`]).
//! * **Counted**: [`calls_during`] names every JNI call a block made, on any
//!   thread, so a test can lock the cost of a symbol.
//! * **Breakable**: [`fail_nth`] fails the n-th call a JVM is allowed to fail
//!   (an allocation, a lookup, a global ref, an attach, a Java method) the
//!   way HotSpot reports it.
//!
//! One process-wide VM (the `jni` crate keeps a singleton), so every test
//! using it runs in its own process.  An unimplemented table entry aborts
//! with its slot number.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, c_char, c_void};
use std::fmt::Write as _;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::ThreadId;

use jni::sys::{
    JNI_EDETACHED, JNI_ENOMEM, JNI_ERR, JNI_OK, JNI_VERSION_1_8, JNIEnv, JNIInvokeInterface_,
    JNINativeInterface_, JavaVM, jarray, jboolean, jbyte, jbyteArray, jclass, jint, jlong,
    jmethodID, jobject, jsize, jstring, jthrowable, jvalue, jweak,
};

const OOM: &str = "java/lang/OutOfMemoryError";

/// A Java object implemented by a test.
pub trait JavaObject: Send + Sync {
    /// Runs `method` (`name + signature`); `Err(class)` throws.  An `int` /
    /// `boolean` method returns its value, a `void` one anything.
    fn call(&self, method: &str, args: &Args) -> Result<jint, &'static str>;
}

/// The arguments of one Java method call.
pub struct Args(*const jvalue);

impl Args {
    fn object(&self, index: usize) -> usize {
        // SAFETY: the caller passes as many values as the signature has.
        let handle = unsafe { (*self.0.add(index)).l };
        world().refs.get(&(handle as usize)).map_or(0, |r| r.object)
    }

    pub fn int(&self, index: usize) -> usize {
        // SAFETY: as in `object`.
        usize::try_from(unsafe { (*self.0.add(index)).i }).expect("non-negative")
    }

    /// The contents of a `byte[]` argument.
    pub fn bytes(&self, index: usize) -> Vec<u8> {
        let object = self.object(index);
        world().array(object).to_vec()
    }

    /// Fill a `byte[]` argument from its start, as `InputStream.read` does.
    pub fn fill(&self, index: usize, data: &[u8]) {
        let object = self.object(index);
        world().array(object)[..data.len()].copy_from_slice(data);
    }
}

#[derive(Clone)]
enum Object {
    Class(String),
    Bytes(Vec<u8>),
    Text(String),
    Throwable(String),
    Direct(usize, usize),
    Java(Arc<dyn JavaObject>),
    Collected,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Local(ThreadId),
    Global,
    Weak,
}

struct Ref {
    object: usize,
    kind: Kind,
}

struct Fault {
    /// Fallible calls still to pass before the failing one.
    remaining: u32,
    /// Allocations that fail after it (an exhausted heap).
    more: u32,
    hit: Option<&'static str>,
}

#[derive(Default)]
struct World {
    objects: Vec<Object>,
    refs: HashMap<usize, Ref>,
    next_ref: usize,
    methods: HashMap<String, usize>,
    calls: BTreeMap<&'static str, u32>,
    violations: Vec<String>,
    /// `(object, method)` of every Java method call attempted.
    log: Vec<(usize, String)>,
    fault: Option<Fault>,
    attached: usize,
    on_detach: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl World {
    fn array(&mut self, object: usize) -> &mut [u8] {
        match self.objects.get_mut(object) {
            Some(Object::Bytes(bytes)) => bytes,
            _ => panic!("object {object} is no byte[]"),
        }
    }

    fn add(&mut self, object: Object) -> usize {
        if self.objects.is_empty() {
            self.objects.push(Object::Collected); // object 0 = null
        }
        self.objects.push(object);
        self.objects.len() - 1
    }

    fn handle(&mut self, object: usize, kind: Kind) -> usize {
        self.next_ref += 16;
        let handle = 0x10_000 + self.next_ref;
        self.refs.insert(handle, Ref { object, kind });
        handle
    }
}

fn world() -> MutexGuard<'static, World> {
    static WORLD: OnceLock<Mutex<World>> = OnceLock::new();
    WORLD
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// What a `JNIEnv` of this VM points at.
#[repr(C)]
struct FakeEnv {
    table: JNIEnv,
    thread: ThreadId,
    pending: Cell<Option<usize>>,
    frames: RefCell<Vec<Vec<usize>>>,
}

thread_local! {
    /// The env of the current thread while it is attached.
    static CURRENT: Cell<*mut FakeEnv> = const { Cell::new(ptr::null_mut()) };
}

impl FakeEnv {
    fn local(&self, object: usize) -> jobject {
        if object == 0 {
            return ptr::null_mut();
        }
        let handle = world().handle(object, Kind::Local(self.thread));
        let mut frames = self.frames.borrow_mut();
        frames.last_mut().expect("a local frame").push(handle);
        drop(frames);
        ptr::without_provenance_mut(handle)
    }

    fn new_local(&self, object: Object) -> jobject {
        let object = world().add(object);
        self.local(object)
    }

    fn throw(&self, class: &str) {
        let object = world().add(Object::Throwable(class.to_owned()));
        self.pending.set(Some(object));
    }

    fn pop_frame(&self) {
        let popped = self.frames.borrow_mut().pop().expect("a frame to pop");
        let mut world = world();
        for handle in popped {
            world.refs.remove(&handle);
        }
    }

    /// The object behind a live reference this thread may use (0 = null).
    fn resolve(&self, function: &str, handle: jobject) -> usize {
        if handle.is_null() {
            return 0;
        }
        let mut world = world();
        match world.refs.get(&(handle as usize)) {
            Some(Ref { object, kind }) if !matches!(kind, Kind::Local(t) if *t != self.thread) => {
                *object
            }
            other => {
                let state = other.map_or("a deleted or unknown reference", |_| "a foreign local");
                world.violations.push(format!("{function} on {state}"));
                0
            }
        }
    }
}

fn attach(owner: &str) -> *mut FakeEnv {
    let env = Box::into_raw(Box::new(FakeEnv {
        table: native_table(),
        thread: std::thread::current().id(),
        pending: Cell::new(None),
        frames: RefCell::new(vec![Vec::new()]),
    }));
    let previous = CURRENT.replace(env);
    assert!(previous.is_null(), "{owner}: thread attached twice");
    env
}

/// Every call goes through here: count it and check the common contract.
fn enter(env: *mut JNIEnv, function: &'static str, exception_safe: bool) -> &'static FakeEnv {
    // SAFETY: the only envs handed out are leaked / live `FakeEnv`s.
    let env = unsafe { &*env.cast::<FakeEnv>() };
    let mut world = world();
    *world.calls.entry(function).or_default() += 1;
    if env.thread != std::thread::current().id() {
        world
            .violations
            .push(format!("{function} on another thread's env"));
    }
    if !exception_safe && env.pending.get().is_some() {
        world
            .violations
            .push(format!("{function} with an exception pending"));
    }
    env
}

/// Whether this fallible call is the one that has to fail, or an allocation
/// failing after it.
fn fails(function: &'static str, allocation: bool) -> bool {
    let mut world = world();
    let Some(fault) = world.fault.as_mut() else {
        return false;
    };
    if fault.hit.is_some() {
        let fail = allocation && fault.more > 0;
        fault.more -= u32::from(fail);
        return fail;
    }
    if fault.remaining > 0 {
        fault.remaining -= 1;
        return false;
    }
    fault.hit = Some(function);
    true
}

fn text(chars: *const c_char) -> String {
    // SAFETY: every caller passes a NUL-terminated string.
    unsafe { CStr::from_ptr(chars) }
        .to_string_lossy()
        .into_owned()
}

fn superclass(class: &str) -> Option<&'static str> {
    Some(match class {
        "java/lang/Throwable" | "java/lang/Object" => return None,
        "java/lang/RuntimeException" | "java/io/IOException" => "java/lang/Exception",
        "java/lang/IllegalArgumentException" => "java/lang/RuntimeException",
        "com/devfive/vespera/bridge/VesperaStreamAbortedException" => "java/io/IOException",
        "java/lang/NoClassDefFoundError" | "java/lang/NoSuchMethodError" => {
            "java/lang/LinkageError"
        }
        name if name.ends_with("Exception") || name.ends_with("Error") => "java/lang/Throwable",
        _ => "java/lang/Object",
    })
}

fn is_a(class: &str, of: &str) -> bool {
    class == of || superclass(class).is_some_and(|parent| is_a(parent, of))
}

fn class_name(object: usize) -> String {
    match world().objects.get(object) {
        Some(Object::Class(name) | Object::Throwable(name)) => name.clone(),
        _ => "java/lang/Object".to_owned(),
    }
}

// ── the JNI functions ───────────────────────────────────────────────────

unsafe extern "system" fn get_version(env: *mut JNIEnv) -> jint {
    enter(env, "GetVersion", false);
    JNI_VERSION_1_8
}

unsafe extern "system" fn find_class(env: *mut JNIEnv, name: *const c_char) -> jclass {
    let env = enter(env, "FindClass", false);
    if fails("FindClass", false) {
        env.throw("java/lang/NoClassDefFoundError");
        return ptr::null_mut();
    }
    env.new_local(Object::Class(text(name)))
}

unsafe extern "system" fn is_assignable_from(e: *mut JNIEnv, sub: jclass, sup: jclass) -> jboolean {
    let env = enter(e, "IsAssignableFrom", false);
    let (sub, sup) = (env.resolve("from", sub), env.resolve("to", sup));
    is_a(&class_name(sub), &class_name(sup))
}

unsafe extern "system" fn is_instance_of(env: *mut JNIEnv, o: jobject, class: jclass) -> jboolean {
    let env = enter(env, "IsInstanceOf", false);
    let (object, class) = (env.resolve("of", o), env.resolve("class", class));
    is_a(&class_name(object), &class_name(class))
}

unsafe extern "system" fn throw_new(e: *mut JNIEnv, class: jclass, _: *const c_char) -> jint {
    let env = enter(e, "ThrowNew", false);
    let class = class_name(env.resolve("ThrowNew", class));
    env.throw(if fails("ThrowNew", true) { OOM } else { &class });
    JNI_OK
}

unsafe extern "system" fn throw(env: *mut JNIEnv, throwable: jthrowable) -> jint {
    let env = enter(env, "Throw", false);
    let class = class_name(env.resolve("Throw", throwable));
    env.throw(&class);
    JNI_OK
}

unsafe extern "system" fn exception_occurred(env: *mut JNIEnv) -> jthrowable {
    let env = enter(env, "ExceptionOccurred", true);
    env.pending
        .get()
        .map_or(ptr::null_mut(), |object| env.local(object))
}

unsafe extern "system" fn exception_clear(env: *mut JNIEnv) {
    enter(env, "ExceptionClear", true).pending.set(None);
}

unsafe extern "system" fn exception_check(env: *mut JNIEnv) -> jboolean {
    enter(env, "ExceptionCheck", true).pending.get().is_some()
}

unsafe extern "system" fn push_local_frame(env: *mut JNIEnv, _: jint) -> jint {
    let env = enter(env, "PushLocalFrame", true);
    if fails("PushLocalFrame", true) {
        env.throw(OOM);
        return JNI_ENOMEM;
    }
    env.frames.borrow_mut().push(Vec::new());
    JNI_OK
}

unsafe extern "system" fn pop_local_frame(env: *mut JNIEnv, result: jobject) -> jobject {
    let env = enter(env, "PopLocalFrame", true);
    let object = env.resolve("PopLocalFrame", result);
    env.pop_frame();
    env.local(object)
}

fn new_ref(env: *mut JNIEnv, function: &'static str, obj: jobject, kind: Kind) -> jobject {
    let env = enter(env, function, false);
    let object = env.resolve(function, obj);
    let gone = matches!(world().objects.get(object), Some(Object::Collected) | None);
    if gone || fails(function, true) {
        if kind == Kind::Weak && !gone {
            env.throw(OOM); // HotSpot: "C heap space"
        }
        return ptr::null_mut();
    }
    ptr::without_provenance_mut(world().handle(object, kind))
}

unsafe extern "system" fn new_global_ref(env: *mut JNIEnv, obj: jobject) -> jobject {
    new_ref(env, "NewGlobalRef", obj, Kind::Global)
}

unsafe extern "system" fn new_weak_global_ref(env: *mut JNIEnv, obj: jobject) -> jweak {
    new_ref(env, "NewWeakGlobalRef", obj, Kind::Weak)
}

unsafe extern "system" fn is_same_object(env: *mut JNIEnv, a: jobject, b: jobject) -> jboolean {
    let env = enter(env, "IsSameObject", false);
    let object = |handle| {
        let object = env.resolve("IsSameObject", handle);
        let collected = matches!(world().objects.get(object), Some(Object::Collected));
        if collected { 0 } else { object }
    };
    object(a) == object(b)
}

unsafe extern "system" fn new_local_ref(env: *mut JNIEnv, obj: jobject) -> jobject {
    let env = enter(env, "NewLocalRef", false);
    let object = env.resolve("NewLocalRef", obj);
    if matches!(world().objects.get(object), Some(Object::Collected) | None) {
        return ptr::null_mut();
    }
    env.local(object)
}

fn delete(env: *mut JNIEnv, function: &'static str, obj: jobject, matches: fn(Kind) -> bool) {
    let env = enter(env, function, true);
    let mut world = world();
    match world.refs.get(&(obj as usize)).map(|r| r.kind) {
        Some(kind) if matches(kind) && !matches!(kind, Kind::Local(t) if t != env.thread) => {
            world.refs.remove(&(obj as usize));
        }
        other => world.violations.push(format!("{function} of {other:?}")),
    }
}

unsafe extern "system" fn delete_global_ref(env: *mut JNIEnv, obj: jobject) {
    delete(env, "DeleteGlobalRef", obj, |kind| kind == Kind::Global);
}

unsafe extern "system" fn delete_weak_global_ref(env: *mut JNIEnv, obj: jweak) {
    delete(env, "DeleteWeakGlobalRef", obj, |kind| kind == Kind::Weak);
}

unsafe extern "system" fn delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    delete(env, "DeleteLocalRef", obj, |kind| {
        matches!(kind, Kind::Local(_))
    });
}

unsafe extern "system" fn get_object_class(env: *mut JNIEnv, obj: jobject) -> jclass {
    let env = enter(env, "GetObjectClass", false);
    let class = class_name(env.resolve("GetObjectClass", obj));
    env.new_local(Object::Class(class))
}

fn method_id(env: *mut JNIEnv, function: &'static str, id: String) -> jmethodID {
    let env = enter(env, function, false);
    if fails(function, false) {
        env.throw("java/lang/NoSuchMethodError");
        return ptr::null_mut();
    }
    let mut world = world();
    let next = 0x100 + world.methods.len() * 16;
    ptr::without_provenance_mut(*world.methods.entry(id).or_insert(next))
}

unsafe extern "system" fn get_method_id(
    env: *mut JNIEnv,
    _class: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    method_id(env, "GetMethodID", text(name) + &text(sig))
}

unsafe extern "system" fn get_static_method_id(
    env: *mut JNIEnv,
    _class: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    method_id(env, "GetStaticMethodID", text(name) + &text(sig))
}

fn method_name(id: jmethodID) -> String {
    let world = world();
    let found = world.methods.iter().find(|(_, v)| **v == id as usize);
    found.map_or_else(|| panic!("unknown method ID"), |(name, _)| name.clone())
}

/// The common part of the `Call*MethodA` functions.
fn call(
    env: *mut JNIEnv,
    function: &'static str,
    obj: jobject,
    id: jmethodID,
    args: *const jvalue,
) -> jint {
    let env = enter(env, function, false);
    let object = env.resolve(function, obj);
    let method = method_name(id);
    world().log.push((object, method.clone()));
    if fails(function, false) {
        env.throw("java/io/IOException");
        return 0;
    }
    let Some(Object::Java(java)) = world().objects.get(object).cloned() else {
        panic!("{function}: {method} on an object without methods");
    };
    java.call(&method, &Args(args)).unwrap_or_else(|class| {
        env.throw(class);
        0
    })
}

type M = jmethodID;
type A = *const jvalue;

unsafe extern "system" fn call_void_method(env: *mut JNIEnv, obj: jobject, id: M, args: A) {
    call(env, "CallVoidMethodA", obj, id, args);
}

unsafe extern "system" fn call_int_method(env: *mut JNIEnv, obj: jobject, id: M, args: A) -> jint {
    call(env, "CallIntMethodA", obj, id, args)
}

unsafe extern "system" fn call_boolean_method(
    env: *mut JNIEnv,
    obj: jobject,
    id: M,
    args: A,
) -> jboolean {
    call(env, "CallBooleanMethodA", obj, id, args) != 0
}

/// Only `Thread.getContextClassLoader()`: `null` (the bootstrap loader).
unsafe extern "system" fn call_object_method(
    env: *mut JNIEnv,
    _obj: jobject,
    _id: M,
    _args: A,
) -> jobject {
    enter(env, "CallObjectMethodA", false);
    ptr::null_mut()
}

/// `Thread.currentThread()` and `Class.forName(name, init, loader)`.
unsafe extern "system" fn call_static_object_method(
    env: *mut JNIEnv,
    _class: jclass,
    id: M,
    args: A,
) -> jobject {
    let env = enter(env, "CallStaticObjectMethodA", false);
    let method = method_name(id);
    if !method.starts_with("forName") {
        return env.new_local(Object::Text(method));
    }
    let name = Args(args).object(0);
    let class = match world().objects.get(name) {
        Some(Object::Text(name)) => name.replace('.', "/"),
        _ => panic!("Class.forName without a name"),
    };
    env.new_local(Object::Class(class))
}

unsafe extern "system" fn new_object(e: *mut JNIEnv, class: jclass, _: M, _: A) -> jobject {
    let env = enter(e, "NewObjectA", false);
    let class = class_name(env.resolve("NewObjectA", class));
    if fails("NewObjectA", true) {
        env.throw(OOM);
        return ptr::null_mut();
    }
    env.new_local(Object::Throwable(class))
}

unsafe extern "system" fn new_string_utf(env: *mut JNIEnv, chars: *const c_char) -> jstring {
    let env = enter(env, "NewStringUTF", false);
    if fails("NewStringUTF", true) {
        env.throw(OOM);
        return ptr::null_mut();
    }
    env.new_local(Object::Text(text(chars)))
}

unsafe extern "system" fn get_array_length(env: *mut JNIEnv, array: jarray) -> jsize {
    let env = enter(env, "GetArrayLength", false);
    let object = env.resolve("GetArrayLength", array);
    jsize::try_from(world().array(object).len()).expect("a small array")
}

unsafe extern "system" fn new_byte_array(env: *mut JNIEnv, len: jsize) -> jbyteArray {
    let env = enter(env, "NewByteArray", false);
    if fails("NewByteArray", true) {
        env.throw(OOM);
        return ptr::null_mut();
    }
    let len = usize::try_from(len).expect("a non-negative length");
    env.new_local(Object::Bytes(vec![0; len]))
}

/// The checked region of an array (`None` = out of bounds, thrown).
fn region(
    env: &FakeEnv,
    function: &str,
    array: jbyteArray,
    start: jsize,
    len: jsize,
) -> Option<(usize, std::ops::Range<usize>)> {
    let object = env.resolve(function, array);
    let range = usize::try_from(start)
        .ok()
        .zip(usize::try_from(len).ok())
        .map(|(start, len)| start..start + len)
        .filter(|range| range.end <= world().array(object).len());
    if range.is_none() {
        world()
            .violations
            .push(format!("{function} out of bounds: {start} + {len}"));
        env.throw("java/lang/ArrayIndexOutOfBoundsException");
    }
    range.map(|range| (object, range))
}

unsafe extern "system" fn get_byte_array_region(
    env: *mut JNIEnv,
    array: jbyteArray,
    start: jsize,
    len: jsize,
    buf: *mut jbyte,
) {
    let env = enter(env, "GetByteArrayRegion", false);
    if let Some((object, range)) = region(env, "GetByteArrayRegion", array, start, len) {
        let mut world = world();
        let source = &world.array(object)[range];
        // SAFETY: the caller provides `len` writable bytes.
        unsafe { ptr::copy_nonoverlapping(source.as_ptr(), buf.cast(), source.len()) };
    }
}

unsafe extern "system" fn set_byte_array_region(
    env: *mut JNIEnv,
    array: jbyteArray,
    start: jsize,
    len: jsize,
    buf: *const jbyte,
) {
    let env = enter(env, "SetByteArrayRegion", false);
    if let Some((object, range)) = region(env, "SetByteArrayRegion", array, start, len) {
        // SAFETY: the caller provides `len` readable bytes.
        let source = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), range.len()) };
        world().array(object)[range].copy_from_slice(source);
    }
}

unsafe extern "system" fn get_java_vm(env: *mut JNIEnv, into: *mut *mut JavaVM) -> jint {
    enter(env, "GetJavaVM", false);
    // SAFETY: the caller provides the out pointer.
    unsafe { *into = vm() };
    JNI_OK
}

fn direct(env: *mut JNIEnv, function: &'static str, buf: jobject) -> Option<(usize, usize)> {
    let object = enter(env, function, false).resolve(function, buf);
    match world().objects.get(object) {
        Some(Object::Direct(address, capacity)) => Some((*address, *capacity)),
        _ => None,
    }
}

unsafe extern "system" fn get_direct_buffer_address(env: *mut JNIEnv, buf: jobject) -> *mut c_void {
    direct(env, "GetDirectBufferAddress", buf).map_or(ptr::null_mut(), |(address, _)| {
        ptr::with_exposed_provenance_mut(address)
    })
}

unsafe extern "system" fn get_direct_buffer_capacity(env: *mut JNIEnv, buf: jobject) -> jlong {
    direct(env, "GetDirectBufferCapacity", buf).map_or(-1, |(_, capacity)| {
        jlong::try_from(capacity).expect("a small buffer")
    })
}

/// Prints the slot of an unimplemented function and aborts.
unsafe extern "system" fn unsupported<const SLOT: usize>() {
    eprintln!("fake JVM: JNI function #{SLOT} is not implemented");
    std::process::abort();
}

const SLOTS: usize = size_of::<JNINativeInterface_>() / size_of::<*const c_void>();

fn native_table() -> *const JNINativeInterface_ {
    static TABLE: OnceLock<usize> = OnceLock::new();
    macro_rules! stubs {
        ($table:ident; $($hundreds:literal)*; $tens:tt) => { $(stubs!(@ $table $hundreds $tens);)* };
        (@ $table:ident $hundreds:literal [$($tens:literal)*]) => { $(stubs!(# $table $hundreds, $tens);)* };
        (# $table:ident $h:literal, $t:literal) => {
            stubs!(! $table $h, $t, 0 1 2 3 4 5 6 7 8 9);
        };
        (! $table:ident $h:literal, $t:literal, $($unit:literal)*) => { $({
            const SLOT: usize = $h * 100 + $t * 10 + $unit;
            if SLOT < SLOTS { $table[SLOT] = unsupported::<SLOT> as *const c_void; }
        })* };
    }
    let table = *TABLE.get_or_init(|| {
        let mut slots = vec![ptr::null::<c_void>(); SLOTS].into_boxed_slice();
        stubs!(slots; 0 1 2; [0 1 2 3 4 5 6 7 8 9]);
        let table = Box::into_raw(slots).cast::<JNINativeInterface_>();
        // SAFETY: `table` is a leaked allocation of the struct's size; every
        // field is a function pointer (written, never read, here).
        unsafe {
            (*table).v1_1.GetVersion = get_version;
            (*table).v1_1.FindClass = find_class;
            (*table).v1_1.IsAssignableFrom = is_assignable_from;
            (*table).v1_1.IsInstanceOf = is_instance_of;
            (*table).v1_1.ThrowNew = throw_new;
            (*table).v1_1.Throw = throw;
            (*table).v1_1.ExceptionOccurred = exception_occurred;
            (*table).v1_1.ExceptionClear = exception_clear;
            (*table).v1_2.ExceptionCheck = exception_check;
            (*table).v1_2.PushLocalFrame = push_local_frame;
            (*table).v1_2.PopLocalFrame = pop_local_frame;
            (*table).v1_1.NewGlobalRef = new_global_ref;
            (*table).v1_2.NewWeakGlobalRef = new_weak_global_ref;
            (*table).v1_2.NewLocalRef = new_local_ref;
            (*table).v1_1.IsSameObject = is_same_object;
            (*table).v1_1.DeleteGlobalRef = delete_global_ref;
            (*table).v1_2.DeleteWeakGlobalRef = delete_weak_global_ref;
            (*table).v1_1.DeleteLocalRef = delete_local_ref;
            (*table).v1_1.GetObjectClass = get_object_class;
            (*table).v1_1.GetMethodID = get_method_id;
            (*table).v1_1.GetStaticMethodID = get_static_method_id;
            (*table).v1_1.CallVoidMethodA = call_void_method;
            (*table).v1_1.CallIntMethodA = call_int_method;
            (*table).v1_1.CallBooleanMethodA = call_boolean_method;
            (*table).v1_1.CallObjectMethodA = call_object_method;
            (*table).v1_1.CallStaticObjectMethodA = call_static_object_method;
            (*table).v1_1.NewObjectA = new_object;
            (*table).v1_1.NewStringUTF = new_string_utf;
            (*table).v1_1.GetArrayLength = get_array_length;
            (*table).v1_1.NewByteArray = new_byte_array;
            (*table).v1_1.GetByteArrayRegion = get_byte_array_region;
            (*table).v1_1.SetByteArrayRegion = set_byte_array_region;
            (*table).v1_1.GetJavaVM = get_java_vm;
            (*table).v1_4.GetDirectBufferAddress = get_direct_buffer_address;
            (*table).v1_4.GetDirectBufferCapacity = get_direct_buffer_capacity;
        }
        table.expose_provenance()
    });
    ptr::with_exposed_provenance(table)
}

// ── the invocation interface ────────────────────────────────────────────

fn count_vm(function: &'static str) {
    *world().calls.entry(function).or_default() += 1;
}

unsafe extern "system" fn get_env(_: *mut JavaVM, env: *mut *mut c_void, _: jint) -> jint {
    count_vm("GetEnv");
    let current = CURRENT.get();
    // SAFETY: the caller provides the out pointer.
    unsafe { *env = current.cast() };
    if current.is_null() {
        JNI_EDETACHED
    } else {
        JNI_OK
    }
}

fn attach_native(function: &'static str, env: *mut *mut c_void) -> jint {
    count_vm(function);
    if fails(function, false) {
        return JNI_ERR;
    }
    // SAFETY: the caller provides the out pointer.
    unsafe { *env = attach(function).cast() };
    world().attached += 1;
    JNI_OK
}

unsafe extern "system" fn attach_current(
    _: *mut JavaVM,
    env: *mut *mut c_void,
    _: *mut c_void,
) -> jint {
    attach_native("AttachCurrentThread", env)
}

unsafe extern "system" fn attach_as_daemon(
    _: *mut JavaVM,
    env: *mut *mut c_void,
    _: *mut c_void,
) -> jint {
    attach_native("AttachCurrentThreadAsDaemon", env)
}

unsafe extern "system" fn detach(_: *mut JavaVM) -> jint {
    count_vm("DetachCurrentThread");
    let env = CURRENT.replace(ptr::null_mut());
    if env.is_null() {
        world()
            .violations
            .push("detach of a detached thread".into());
        return JNI_ERR;
    }
    // SAFETY: created by `attach` on this thread, no longer reachable.
    let env = unsafe { Box::from_raw(env) };
    env.pop_frame();
    let hook = {
        let mut world = world();
        world.attached -= 1;
        world.on_detach.clone()
    };
    if let Some(hook) = hook {
        hook();
    }
    JNI_OK
}

/// The one `JavaVM`.
pub fn vm() -> *mut JavaVM {
    static VM: OnceLock<usize> = OnceLock::new();
    let vm = *VM.get_or_init(|| {
        const LEN: usize = size_of::<JNIInvokeInterface_>() / size_of::<*const c_void>();
        let slots = vec![unsupported::<999> as *const c_void; LEN].into_boxed_slice();
        let table = Box::into_raw(slots).cast::<JNIInvokeInterface_>();
        // SAFETY: as in `native_table`.
        unsafe {
            (*table).v1_2.GetEnv = get_env;
            (*table).v1_1.AttachCurrentThread = attach_current;
            (*table).v1_1.DetachCurrentThread = detach;
            (*table).v1_4.AttachCurrentThreadAsDaemon = attach_as_daemon;
        }
        let vm: *mut JavaVM = Box::into_raw(Box::new(table.cast_const()));
        vm.expose_provenance()
    });
    ptr::with_exposed_provenance_mut(vm)
}

// ── the tests' view ─────────────────────────────────────────────────────

/// Call a native method the way the JVM does: on an attached (Java) thread,
/// with its own local frame.  Returns what `body` returned (local refs die
/// with the frame, so extract their contents in it) and the class of the
/// exception it left for Java.
pub fn native_call<T>(body: impl FnOnce(*mut JNIEnv) -> T) -> (T, Option<String>) {
    let mut current = CURRENT.get();
    if current.is_null() {
        current = attach("Java thread");
    }
    // SAFETY: attached above, freed only by a detach (never for this thread).
    let env = unsafe { &*current };
    env.frames.borrow_mut().push(Vec::new());
    let result = body(current.cast());
    env.pop_frame();
    let thrown = env.pending.take().map(class_name);
    (result, thrown)
}

/// A local reference to a new object in the running native frame.
pub fn local<T: JavaObject + 'static>(env: *mut JNIEnv, object: &Arc<T>) -> (jobject, usize) {
    // SAFETY: `native_call` hands out the current thread's `FakeEnv`.
    let env = unsafe { &*env.cast::<FakeEnv>() };
    let java: Arc<dyn JavaObject> = Arc::<T>::clone(object);
    let object = world().add(Object::Java(java));
    (env.local(object), object)
}

/// A local `byte[]` holding `bytes`.
pub fn local_bytes(env: *mut JNIEnv, bytes: &[u8]) -> jbyteArray {
    // SAFETY: as in `local`.
    unsafe { &*env.cast::<FakeEnv>() }.new_local(Object::Bytes(bytes.to_vec()))
}

/// A local direct `ByteBuffer` over `region`.
pub fn local_direct(env: *mut JNIEnv, region: &mut [u8]) -> jobject {
    let address = region.as_mut_ptr().expose_provenance();
    // SAFETY: as in `local`.
    unsafe { &*env.cast::<FakeEnv>() }.new_local(Object::Direct(address, region.len()))
}

/// The contents of a returned `byte[]` (`None` = `null`).
pub fn contents(array: jbyteArray) -> Option<Vec<u8>> {
    let mut world = world();
    let object = world.refs.get(&(array as usize)).map(|r| r.object)?;
    Some(world.array(object).to_vec())
}

/// The JNI calls (`name*count`, sorted) `body` and the threads it waits for made.
pub fn calls_during(body: impl FnOnce()) -> String {
    world().calls.clear();
    body();
    let mut out = String::new();
    for (function, count) in &world().calls {
        let separator = if out.is_empty() { "" } else { " " };
        let _ = write!(out, "{separator}{function}*{count}");
    }
    out
}

/// Fail the `n`-th (from 0) fallible JNI call from now on, and the `more`
/// allocations that follow it.
pub fn fail_nth(n: u32, more: u32) {
    world().fault = Some(Fault {
        remaining: n,
        more,
        hit: None,
    });
}

/// Disarm [`fail_nth`]: the function that failed (`None` = never reached).
pub fn take_fault() -> Option<&'static str> {
    world().fault.take().and_then(|fault| fault.hit)
}

pub fn take_violations() -> Vec<String> {
    std::mem::take(&mut world().violations)
}

/// How often `method` (`name + signature`) was called on `object`, throwing
/// calls included.
pub fn attempts(object: usize, method: &str) -> usize {
    let world = world();
    let calls = world.log.iter();
    calls.filter(|(o, m)| *o == object && m == method).count()
}

/// Global and weak references to `object`.
pub fn pinned(object: usize) -> usize {
    let world = world();
    let refs = world.refs.values();
    refs.filter(|r| r.object == object && !matches!(r.kind, Kind::Local(_)))
        .count()
}

/// `(strong, weak)` global references to `byte[]`s.
pub fn pinned_arrays() -> (usize, usize) {
    let world = world();
    let count = |kind| {
        let refs = world.refs.values().filter(|r| r.kind == kind);
        refs.filter(|r| matches!(world.objects[r.object], Object::Bytes(_)))
            .count()
    };
    (count(Kind::Global), count(Kind::Weak))
}

/// Local references the daemon-attached threads hold right now.
pub fn foreign_locals() -> usize {
    let me = std::thread::current().id();
    let world = world();
    let refs = world.refs.values();
    refs.filter(|r| matches!(r.kind, Kind::Local(thread) if thread != me))
        .count()
}

/// A garbage collection: every object only weakly referenced is reclaimed.
pub fn collect_garbage() {
    let mut world = world();
    for object in 1..world.objects.len() {
        let mut refs = world.refs.values().filter(|r| r.object == object);
        if refs.all(|r| r.kind == Kind::Weak) {
            world.objects[object] = Object::Collected;
        }
    }
}

/// Threads attached through `AttachCurrentThreadAsDaemon` right now.
pub fn attached_daemons() -> usize {
    world().attached
}

/// Run `hook` inside every later `DetachCurrentThread`.
pub fn on_detach(hook: impl Fn() + Send + Sync + 'static) {
    world().on_detach = Some(Arc::new(hook));
}
