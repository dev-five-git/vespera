//! Where the current macro invocation stands, as every thread of it sees it.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use proc_macro2::{LineColumn, Span, TokenStream, TokenTree};

use super::file_cache;
use crate::collector::FileScope;

/// The file the current macro invocation stands in, read through one seam so
/// unit tests can name it (`src/bin/` entries need one; a fallback span has no
/// file).
pub fn call_site_file() -> Option<PathBuf> {
    call_site_path().as_deref().map(Path::to_path_buf)
}

/// Places the current invocation where `name` stands, the name of the item it is
/// on or of the type it makes or reads: whoever asks for its file, its line or its
/// module gets those of the name.
///
/// `Span::call_site()` tells the same, unless a `macro_rules!` writes the
/// invocation. It is in the body of that macro then, often in another file, while
/// every name around it is resolved where the macro is called. What the macro is
/// given is written there: as a rule the name, else one of the `others`, the
/// tokens of the rest (a path, a model, a field). A macro that writes the whole
/// invocation tells nothing of where it is called, but another item of the same call
/// may have (`struct $model` beside a handler that names it by an alias). Without one
/// the place is that of the macro.
///
/// `keyword` is a token no call hands to the macro that writes the item (its `fn` or
/// `struct`): it has the number of the call where the name has none, one that is given
/// but stands in the macro (`$name:tt`, written a second time or handed on).
pub fn place_at(name: Span, keyword: Span, others: impl FnOnce() -> TokenStream) -> Told {
    let mut named = CallSite::of(name);
    if let Some(site) = named.as_mut().filter(|site| !site.in_macro_rules()) {
        site.keyword = Some(keyword);
        keep(named);
        return Told::Name;
    }
    if named.is_none() && crate::macro_storage::in_long_lived_server() {
        // An editor's host tells the file of no token.
        return Told::Nothing(None);
    }
    let call = calls().of_item(call_of(keyword), call_of(name));
    let mut given = spans(others()).filter_map(CallSite::of);
    let (told, mut site) = if let Some(given) = given.find(|site| !site.in_macro_rules()) {
        if let Some(call) = call {
            let place = (given.file.to_path_buf(), given.start());
            calls().tell(call, place);
        }
        (Told::Token(given.token), given)
    } else if let Some((file, start)) = call.and_then(place_of_call) {
        let sibling = CallSite {
            file: file.into(),
            start: OnceCell::from(start),
            token: name,
            name: None,
            keyword: None,
        };
        (Told::Sibling, sibling)
    } else {
        // A macro does write what stands in one, whether or not the compiler tells the
        // number of the call: 0, which is that of none, has no place.
        let call = call.or_else(|| named.is_some().then_some(0));
        keep(named.or_else(|| CallSite::of(Span::call_site())));
        return Told::Nothing(call);
    };
    site.name = named.map(Box::new);
    keep(Some(site));
    told
}

/// Tells the other items of a macro call where it is, of an item that is placed by its
/// name and that its file declares nowhere: the call hands the name to the macro. (Of
/// any other one there is nothing to tell, or [`place_at`] has.)
pub fn tell_the_call() {
    let site = expansion_site();
    let call = site.as_ref().and_then(|site| call_of(site.keyword?));
    if let Some((call, site)) = call.zip(site) {
        let place = (site.file.to_path_buf(), site.start());
        calls().tell(call, place);
    }
}

/// What told [`place_at`] where an invocation stands.
#[derive(Clone, Copy, Debug)]
pub enum Told {
    /// Its name, which is written there.
    Name,
    /// This token: the macro that writes the name is given it.
    Token(Span),
    /// Another item of the same macro call.
    Sibling,
    /// Nothing so far: the macro writes all of it. The number of the call, for
    /// [`place_of_call`]; `None` where the compiler does not tell that a macro does.
    Nothing(Option<u32>),
}

impl Told {
    /// Whether the place is in the call of a macro that writes the name.
    pub const fn is_a_call(self) -> bool {
        matches!(self, Self::Token(_) | Self::Sibling)
    }

    /// The number of the macro call when nothing told where it is.
    pub const fn unplaced(self) -> Option<u32> {
        match self {
            Self::Nothing(call) => call,
            _ => None,
        }
    }
}

/// The `macro_rules!` calls by their numbers ([`call_of`]).
struct Calls {
    /// Where one is, when something told.
    places: BTreeMap<u32, (PathBuf, LineColumn)>,
    /// The call that stands for one at the same place: they write an item between them
    /// (a macro calls another one with a name of its own).
    same: BTreeMap<u32, u32>,
}

impl Calls {
    /// The call that stands for `call`.
    fn for_all(&self, mut call: u32) -> u32 {
        while let Some(other) = self.same.get(&call) {
            call = *other;
        }
        call
    }

    /// The call of an item two calls write tokens of, or one of them.
    fn of_item(&mut self, one: Option<u32>, other: Option<u32>) -> Option<u32> {
        let (Some(one), Some(other)) = (one, other) else {
            return one.or(other);
        };
        let (one, other) = (self.for_all(one), self.for_all(other));
        if one != other {
            self.same.insert(one, other);
            if let Some(place) = self.places.remove(&one) {
                self.tell(other, place);
            }
        }
        Some(other)
    }

    /// Notes where `call` is.
    fn tell(&mut self, call: u32, place: (PathBuf, LineColumn)) {
        let call = self.for_all(call);
        self.places.insert(call, place);
    }
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    places: BTreeMap::new(),
    same: BTreeMap::new(),
});

fn calls() -> std::sync::MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the macro call of that number is, when one of its items told.
pub fn place_of_call(call: u32) -> Option<(PathBuf, LineColumn)> {
    let calls = calls();
    calls.places.get(&calls.for_all(call)).cloned()
}

/// The number the compiler gives the `macro_rules!` call that writes `token`, as the
/// `Debug` of its span begins (`#57 bytes(310..315)`): every token the macro itself
/// writes in that call has it. The text is no promise. Where it reads otherwise no call
/// is known, and each item tells its place alone.
fn call_of(token: Span) -> Option<u32> {
    #[cfg(test)]
    let text = test_call_site::written_as(token);
    #[cfg(not(test))]
    let text = format!("{token:?}");
    call_in(&text)
}

/// [`call_of`] the span `text` is the `Debug` of.
fn call_in(text: &str) -> Option<u32> {
    let (call, place) = text.strip_prefix('#')?.split_once(' ')?;
    let call = call.parse().ok().filter(|call| *call != 0);
    call.filter(|_| place.starts_with("bytes("))
}

/// Where a `macro_rules!` has the name of the item this invocation is on, when it is
/// not given it (`file@line:column`): the same for every item one macro calls so.
pub fn name_in_macro() -> Option<String> {
    let site = expansion_site()?;
    let name = site.name.as_ref()?;
    let LineColumn { line, column } = name.start();
    Some(format!("{}@{line}:{column}", name.file.display()))
}

/// Where the item called `name` counts as written: where the invocation was placed,
/// and where the name is outside of the compiler.
pub fn item_position(name: Span) -> LineColumn {
    expansion_site().map_or_else(|| name.start(), |site| site.start())
}

/// Whether a macro of another file than the invocation's writes it.
pub fn written_elsewhere() -> bool {
    let call = CallSite::of(Span::call_site());
    call.zip(expansion_site())
        .is_some_and(|(call, site)| call.file != site.file)
}

/// The spans of the tokens of `stream`, with those inside its groups.
fn spans(stream: TokenStream) -> impl Iterator<Item = Span> {
    let mut open = vec![stream.into_iter()];
    std::iter::from_fn(move || {
        loop {
            match open.last_mut()?.next() {
                Some(TokenTree::Group(group)) => open.push(group.stream().into_iter()),
                Some(token) => return Some(token.span()),
                None => drop(open.pop()),
            }
        }
    })
}

/// [`call_site_file`] as the shared path this thread keeps: every ask of one
/// macro invocation gets the same allocation, so two answers compare by
/// address.
pub(super) fn call_site_path() -> Option<Rc<Path>> {
    #[cfg(test)]
    {
        if let Some(file) = test_call_site::get() {
            return Some(file);
        }
    }
    if let Pin::Set(pinned) = PINNED.with(|pinned| pinned.borrow().clone()) {
        return pinned;
    }
    asked().map(|site| Rc::clone(&site.file))
}

/// Where the compiler says the current macro invocation is written.
pub struct CallSite {
    file: Rc<Path>,
    /// Asked when first needed: bridge round trips of its own.
    start: OnceCell<LineColumn>,
    /// The token that tells the place. The compiler knows it for as long as this
    /// invocation lasts, so a site is never asked in a later one.
    token: Span,
    /// Where the macro has the name, when another token tells the place.
    name: Option<Box<Self>>,
    /// The token that tells of which macro call the item is, when its name tells the
    /// place ([`tell_the_call`]).
    keyword: Option<Span>,
}

impl CallSite {
    /// The place of `token`; `None` when it is in no file.
    fn of(token: Span) -> Option<Self> {
        let file = ask_file(token)?;
        let file = ASKED.with(|asked| {
            let asked = asked.borrow();
            let previous = asked.as_ref().and_then(|(_, site)| site.as_deref());
            same_or(previous, file)
        });
        Some(Self {
            file,
            start: OnceCell::new(),
            token,
            name: None,
            keyword: None,
        })
    }

    /// The file the macro is invoked in.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Where in the file.
    pub fn start(&self) -> LineColumn {
        *self.start.get_or_init(|| ask_start(self.token))
    }

    /// The line the macro is invoked on (it picks the inline `mod` the call
    /// sits in).
    pub fn line(&self) -> usize {
        self.start().line
    }

    /// Whether the token is written in a `macro_rules!`.
    fn in_macro_rules(&self) -> bool {
        /// Whether a file has the word: hardly one does, and the position is not
        /// asked for then.
        struct HasMacroRules(bool);
        let word = |text: &str| HasMacroRules(text.contains("macro_rules"));
        let has_the_word = file_cache::derived(&self.file, word).is_some_and(|word| word.0);
        let scope = has_the_word.then(|| FileScope::of(&self.file)).flatten();
        scope.is_some_and(|scope| {
            let at = self.start();
            scope.in_macro_rules((at.line, at.column))
        })
    }
}

/// The call site the compiler reports to this thread. `None` where it cannot
/// be asked: while proc-macro2's fallback is forced, on a parallel worker and
/// outside a macro, where `Span::call_site()` is a fallback span with no file.
pub fn expansion_site() -> Option<Rc<CallSite>> {
    if PINNED.with(|pinned| matches!(*pinned.borrow(), Pin::Set(_))) {
        return None;
    }
    asked()
}

/// An answer of the compiler with the epoch it was asked in.
type Asked = (u64, Option<Rc<CallSite>>);

thread_local! {
    /// The compiler's answer for this thread (see [`asked`]).
    static ASKED: std::cell::RefCell<Option<Asked>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static LOCAL_FILE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The compiler's call site on a thread that is not pinned, asked at most once
/// per macro invocation (epoch): the call site is the invocation's own, and
/// every lookup of the invocation would otherwise make a bridge round trip for
/// it (one `schema_type!` call made about fifteen).
fn asked() -> Option<Rc<CallSite>> {
    let epoch = file_cache::current_epoch();
    let known = ASKED.with(|asked| asked.borrow().clone());
    match known {
        Some((at, site)) if at == epoch => site,
        _ => keep(CallSite::of(Span::call_site())),
    }
}

/// Makes `site` the answer for this invocation.
fn keep(site: Option<CallSite>) -> Option<Rc<CallSite>> {
    let site = site.map(Rc::new);
    let answer = (file_cache::current_epoch(), site.clone());
    ASKED.with(|asked| *asked.borrow_mut() = Some(answer));
    site
}

/// The compiler's answer for the file of `token`: one bridge round trip.
fn ask_file(token: Span) -> Option<PathBuf> {
    #[cfg(test)]
    {
        LOCAL_FILE_CALLS.with(|calls| calls.set(calls.get() + 1));
        if let Some((file, _)) = test_call_site::place_of(token) {
            return Some(file);
        }
    }
    file_cache::profile::local_file(token)
}

/// The compiler's answer for its line and column: two more.
fn ask_start(token: Span) -> LineColumn {
    #[cfg(test)]
    if let Some((_, start)) = test_call_site::place_of(token) {
        return start;
    }
    token.start()
}

/// `file` as a shared path: the `previous` call site's own when it is the same
/// file (a crate's macros are expanded file by file), so what is kept for the
/// call-site file is recognised by address in the next invocation too.
fn same_or(previous: Option<&CallSite>, file: PathBuf) -> Rc<Path> {
    let same = previous.filter(|site| site.file.as_os_str() == file.as_os_str());
    same.map_or_else(|| file.into(), |site| Rc::clone(&site.file))
}

/// How many times this thread asked the compiler for its call-site file
/// (tests).
#[cfg(test)]
pub fn local_file_calls() -> usize {
    LOCAL_FILE_CALLS.with(std::cell::Cell::get)
}

/// What [`call_site_file`] answers on a thread that cannot ask the compiler.
#[derive(Clone)]
enum Pin {
    /// Nothing is pinned: the compiler is asked.
    Unset,
    /// This answer (`None`: the invocation has no call-site file).
    Set(Option<Rc<Path>>),
}

thread_local! {
    /// The answer [`call_site_file`] gives on this thread while it cannot ask
    /// the compiler: set while proc-macro2's fallback is forced on it
    /// ([`pin_call_site`]) and on a parallel worker ([`install_call_site`]).
    static PINNED: std::cell::RefCell<Pin> = const { std::cell::RefCell::new(Pin::Unset) };
}

/// Keeps [`call_site_file`] answering what it answered when the pin was
/// taken; released on drop (only by the pin that set it: a nested one, or
/// one taken on a worker, changes and releases nothing).
pub struct CallSitePin {
    set: bool,
}

impl Drop for CallSitePin {
    fn drop(&mut self) {
        if self.set {
            PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Unset);
        }
    }
}

/// Pin this thread's call-site file. Taken BEFORE proc-macro2's fallback is
/// forced: once forced, `Span::call_site()` is a fallback span with no file,
/// [`call_site_file`] answered `None`, and every `crate::` path resolved in
/// the `src/lib.rs` layout — wrong for a `vespera!` invoked from `tests/`,
/// `examples/`, `src/bin/` or a custom target.
///
/// The pin reads the file BEFORE it is set, so it can be `None` only when the
/// compiler's answer is `None` or a fallback force is held process-wide by
/// another thread at that moment. That second case cannot arise in a rustc
/// expansion, which is why it is not handled: the force is held only by an
/// expansion's own thread (it pins before forcing, see
/// `file_cache::force_fallback`) and by the workers it installs (pinned with
/// [`install_call_site`]); the spawning thread is blocked in the scope that joins
/// them, so it cannot pin meanwhile. Threads outside the proc-macro bridge
/// never see a call-site file anyway (their spans are fallback spans), so
/// their `None` is the right answer, not a racy one. A host that expanded
/// two invocations concurrently on two bridge threads would break this proof.
pub fn pin_call_site() -> CallSitePin {
    if PINNED.with(|pinned| matches!(*pinned.borrow(), Pin::Set(_))) {
        return CallSitePin { set: false };
    }
    let file = call_site_path();
    PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Set(file));
    CallSitePin { set: true }
}

/// Make `file` this worker thread's call-site file for good (a parallel
/// worker reads the file its caller captured with [`call_site_file`]; its own
/// span is a fallback span).
pub fn install_call_site(file: Option<PathBuf>) {
    let file = file.map(Rc::from);
    PINNED.with(|pinned| *pinned.borrow_mut() = Pin::Set(file));
}

/// Unit-test override of [`call_site_file`] (per thread; cleared on drop).
#[cfg(test)]
pub mod test_call_site {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use proc_macro2::{LineColumn, Span};

    type Place = (PathBuf, LineColumn);

    /// A token by its text, where it stands and the number of the macro call that writes
    /// it (`0` for one the call is given).
    type Token = (String, Place, u32);

    thread_local! {
        static OVERRIDE: RefCell<Option<Rc<Path>>> = const { RefCell::new(None) };
        static EXPANSION: RefCell<Option<Place>> = const { RefCell::new(None) };
        static TOKENS: RefCell<Vec<Token>> = const { RefCell::new(Vec::new()) };
        static CALL: RefCell<Option<u32>> = const { RefCell::new(None) };
    }

    /// Clears the overrides when dropped.
    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            OVERRIDE.with(|value| *value.borrow_mut() = None);
            TOKENS.with(|tokens| tokens.borrow_mut().clear());
            CALL.with(|call| *call.borrow_mut() = None);
            report(None);
        }
    }

    /// The `Debug` of the span of `token`, as the compiler has it.
    pub(super) fn written_as(token: Span) -> String {
        let known = known(token).map(|(.., call)| call);
        let call = known.or_else(|| CALL.with(|call| *call.borrow()));
        call.map_or_else(
            || format!("{token:?}"),
            |call| format!("#{call} bytes(0..4)"),
        )
    }

    impl Guard {
        /// With what the macro writes written by its call of that number.
        pub fn in_call(self, number: u32) -> Self {
            CALL.with(|call| *call.borrow_mut() = Some(number));
            self
        }

        /// With the token `text` written where `file` has it first after `mark`, as
        /// the compiler tells of what a `macro_rules!` is given, or right after `mark`
        /// (what it is given as a `tt` and writes a second time is where its `$name` is).
        pub fn with_token(self, text: &str, file: &Path, mark: &str) -> Self {
            self.with_token_of(0, text, file, mark)
        }

        /// [`Self::with_token`] of one the macro call of that number writes.
        pub fn with_token_of(self, call: u32, text: &str, file: &Path, mark: &str) -> Self {
            let content = std::fs::read_to_string(file).unwrap();
            let after = content.find(mark).unwrap() + mark.len();
            let at = after + content[after..].find(text).unwrap_or(0);
            let start = content[..at].rfind('\n').map_or(0, |end| end + 1);
            let place = LineColumn {
                line: content[..at].matches('\n').count() + 1,
                column: content[start..at].chars().count(),
            };
            let token = (text.to_owned(), (file.to_path_buf(), place), call);
            TOKENS.with(|tokens| tokens.borrow_mut().push(token));
            self
        }
    }

    /// The compiler reports `site` from now on, to an invocation that asked
    /// already too.
    fn report(site: Option<Place>) {
        EXPANSION.with(|value| *value.borrow_mut() = site);
        super::ASKED.with(|asked| *asked.borrow_mut() = None);
    }

    /// Makes [`super::call_site_file`] answer `file` on this thread.
    pub fn set(file: PathBuf) -> Guard {
        OVERRIDE.with(|value| *value.borrow_mut() = Some(file.into()));
        Guard
    }

    /// Makes the compiler report a macro invoked on `line` of `file` to this
    /// thread, as it does inside an expansion.
    pub fn expand_at(file: PathBuf, line: usize) -> Guard {
        report(Some((file, LineColumn { line, column: 0 })));
        Guard
    }

    /// The override, when one is set.
    pub(super) fn get() -> Option<Rc<Path>> {
        OVERRIDE.with(|value| value.borrow().clone())
    }

    /// What [`Guard::with_token`] says of the text of `token`.
    fn known(token: Span) -> Option<Token> {
        let text = token.source_text()?;
        TOKENS.with(|tokens| {
            let tokens = tokens.borrow();
            tokens.iter().find(|(known, ..)| *known == text).cloned()
        })
    }

    /// Where `token` stands: what is [`known`] of it, else the call site
    /// [`expand_at`] made up.
    pub(super) fn place_of(token: Span) -> Option<Place> {
        let written = known(token).map(|(_, place, _)| place);
        written.or_else(|| EXPANSION.with(|value| value.borrow().clone()))
    }
}

#[cfg(test)]
mod tests_placing;

#[cfg(test)]
mod tests {
    use super::*;

    /// On a thread that is not pinned the compiler is asked once per epoch.
    #[test]
    fn unpinned_answer_is_asked_once_per_epoch() {
        file_cache::bump_epoch();
        let before = local_file_calls();
        let _ = call_site_file();
        let _ = call_site_file();
        assert_eq!(local_file_calls() - before, 1);
        file_cache::bump_epoch();
        let _ = call_site_file();
        assert_eq!(local_file_calls() - before, 2);
        assert!(expansion_site().is_none(), "no macro is expanded here");
        assert_eq!(local_file_calls() - before, 2);
        let site = CallSite {
            file: Path::new("a.rs").into(),
            start: OnceCell::new(),
            token: Span::call_site(),
            name: None,
            keyword: None,
        };
        assert_eq!(site.start(), Span::call_site().start());
    }

    /// The compiler is asked once per invocation, for the file and for the
    /// line, however many lookups ask; the next invocation in the same file
    /// gets the path already kept, one in another file its own.
    #[test]
    fn one_answer_per_invocation_and_one_path_per_file() {
        let expansion = test_call_site::expand_at("src/a.rs".into(), 7);
        file_cache::bump_epoch();
        let before = local_file_calls();
        let first = expansion_site().unwrap();
        assert_eq!((first.file(), first.line()), (Path::new("src/a.rs"), 7));
        assert!(Rc::ptr_eq(&first, &expansion_site().unwrap()));
        assert!(Rc::ptr_eq(&first.file, &call_site_path().unwrap()));
        assert_eq!(local_file_calls() - before, 1);

        file_cache::bump_epoch();
        let second = expansion_site().unwrap();
        assert!(!Rc::ptr_eq(&first, &second), "asked again");
        assert!(Rc::ptr_eq(&first.file, &second.file), "one path per file");
        assert_eq!(local_file_calls() - before, 2);
        let other = same_or(Some(&second), "src/b.rs".into());
        assert_eq!(&*other, Path::new("src/b.rs"));

        // Forced fallback: the file stays known, the compiler is not asked.
        let forced = file_cache::force_fallback();
        assert!(expansion_site().is_none());
        assert!(Rc::ptr_eq(&second.file, &call_site_path().unwrap()));
        drop(forced);
        assert!(expansion_site().is_some());
        drop(expansion);
        assert!(expansion_site().is_none());
    }
}
