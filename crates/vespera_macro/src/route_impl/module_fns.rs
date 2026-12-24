//! The inline module each function of a file is declared in, read off the
//! file's tokens.
//!
//! Every `#[route]` asks where its handler stands: `vespera!` rejects a
//! handler of an inline module, and a return-type alias is looked up from the
//! module that writes it. One pass over the tokens of the file
//! ([`crate::source_tokens`]) per content version answers for all of its
//! handlers, where `cron_impl::inline_module_of`, whose answers it gives,
//! parses the file.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use proc_macro2::LineColumn;

use crate::cron_impl;
use crate::schema_macro::file_cache;
use crate::source_tokens::{self, Token};

/// The functions one file declares at the level of a module: its own, and
/// those of its inline modules.
struct ModuleFns {
    /// Where each name starts, the (unraw) name, and its module's index in
    /// `modules`; in the order of the text.
    fns: Vec<(LineColumn, String, usize)>,
    /// The inline-module paths (`v1::admin`), the file's own (`""`) first.
    modules: Vec<String>,
    /// The names more than one module declares.
    repeated: HashSet<String>,
    /// Whether the text holds `mod` at all (in a string or a comment too).
    mentions_mod: bool,
}

/// What the tokens before the current one started.
enum Started<'a> {
    Nothing,
    /// `fn`
    Fn,
    /// `mod`
    Mod,
    /// `mod <name>`
    Named(&'a str),
}

/// The walk over a file's tokens.
struct Walk<'a> {
    /// The brackets open around the token inside its module: `0` directly in
    /// it, where the module's functions and inline modules are declared.
    depth: usize,
    /// The modules around the token (indices in `modules`), its own last;
    /// empty past a closing bracket nothing opened.
    path: Vec<usize>,
    started: Started<'a>,
    /// Byte offset, name and module of each function.
    fns: Vec<(usize, &'a str, usize)>,
    modules: Vec<String>,
}

impl<'a> Walk<'a> {
    fn token(&mut self, token: Token<'a>) {
        if self.depth > 0 {
            match token {
                Token::Open(_) => self.depth += 1,
                Token::Close => self.depth -= 1,
                Token::Ident { .. } | Token::Semicolon | Token::Other => {}
            }
            return;
        }
        let Some(&module) = self.path.last() else {
            return;
        };
        let started = std::mem::replace(&mut self.started, Started::Nothing);
        match (token, started) {
            (Token::Ident { name, start, .. }, Started::Fn) => self.fns.push((start, name, module)),
            (Token::Ident { name, .. }, Started::Mod) => self.started = Started::Named(name),
            (
                Token::Ident {
                    name: "fn", raw, ..
                },
                _,
            ) if !raw => self.started = Started::Fn,
            (
                Token::Ident {
                    name: "mod", raw, ..
                },
                _,
            ) if !raw => self.started = Started::Mod,
            (Token::Open(b'{'), Started::Named(name)) => self.enter(module, name),
            (Token::Open(_), _) => self.depth = 1,
            (Token::Close, _) => {
                self.path.pop();
            }
            (Token::Ident { .. } | Token::Semicolon | Token::Other, _) => {}
        }
    }

    /// Goes into the inline module `name` of the module at index `around`.
    fn enter(&mut self, around: usize, name: &str) {
        let around = &self.modules[around];
        let path = if around.is_empty() {
            name.to_owned()
        } else {
            format!("{around}::{name}")
        };
        self.path.push(self.modules.len());
        self.modules.push(path);
    }
}

impl ModuleFns {
    /// The [`ModuleFns`] of a file's text; `None` when its tokens cannot be
    /// read to the end or its brackets do not match.
    fn read(text: &str) -> Option<Self> {
        let mut walk = Walk {
            depth: 0,
            path: vec![0],
            started: Started::Nothing,
            fns: Vec::new(),
            modules: vec![String::new()],
        };
        source_tokens::read(text, &mut |token| walk.token(token))?;
        if walk.depth > 0 || walk.path.len() != 1 {
            return None;
        }
        // rustc counts lines and columns without a byte order mark.
        let mut line_start = text.len() - cron_impl::without_bom(text).len();
        let mut line = 1;
        let mut fns = Vec::with_capacity(walk.fns.len());
        for (start, name, module) in &walk.fns {
            let before = &text[line_start..*start];
            if let Some(newline) = before.rfind('\n') {
                line += before.matches('\n').count();
                line_start += newline + 1;
            }
            let column = text[line_start..*start].chars().count();
            fns.push((LineColumn { line, column }, (*name).to_owned(), *module));
        }
        Some(Self {
            fns,
            repeated: repeated(&walk),
            modules: walk.modules,
            mentions_mod: text.contains("mod"),
        })
    }

    /// The module of the function `name` whose name starts at `at`.
    fn module_of(&self, name: &str, at: LineColumn) -> Option<&str> {
        let found = self.fns.binary_search_by(|(start, ..)| start.cmp(&at));
        let (_, declared, module) = &self.fns[found.ok()?];
        (declared == name).then(|| self.modules[*module].as_str())
    }
}

/// The function names more than one module of `walk` declares.
fn repeated(walk: &Walk) -> HashSet<String> {
    let mut repeated = HashSet::new();
    if walk.modules.len() > 1 {
        let mut declared = HashMap::new();
        for (_, name, module) in &walk.fns {
            let first: usize = *declared.entry(name).or_insert(*module);
            if walk.modules[first] != walk.modules[*module] {
                repeated.insert((*name).to_owned());
            }
        }
    }
    repeated
}

/// The [`ModuleFns`] of the file at `path`, read once per content version;
/// `None` when the file cannot be read.
fn module_fns(path: &Path) -> Option<Rc<Option<ModuleFns>>> {
    file_cache::derived(path, ModuleFns::read)
}

/// The path of the inline module that declares the function `name` (unraw)
/// whose name starts at `at` in `file`: what [`cron_impl::inline_module_of`]
/// answers.
pub fn inline_module_of(file: Option<&Path>, name: &str, at: LineColumn) -> Option<String> {
    let path = file?;
    let fns = module_fns(path)?;
    let known = fns.as_ref().as_ref();
    match known.and_then(|fns| fns.module_of(name, at)) {
        Some(module) => Some(module.to_owned()),
        // The file declares no such function: a macro invocation named it
        // (`handler!(list);`). Where the text holds no `mod` the name still
        // stands at the file's level.
        None if known.is_some_and(|fns| fns.mentions_mod) => None,
        None => cron_impl::inline_module_of(path.to_str(), name, at),
    }
}

/// Whether more than one module of `file` may declare a function `name`.
pub fn may_repeat(file: &Path, name: &str) -> bool {
    module_fns(file).is_none_or(|fns| {
        let fns = fns.as_ref().as_ref();
        fns.is_none_or(|fns| fns.repeated.contains(name))
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Every function of `text`: `line:column module name`.
    fn listed(text: &str) -> Option<Vec<String>> {
        let found = ModuleFns::read(text)?;
        let list = found.fns.iter().map(|(at, name, module)| {
            format!(
                "{}:{} {}/{name}",
                at.line, at.column, found.modules[*module]
            )
        });
        Some(list.collect())
    }

    /// [`listed`] off a parse of `text`.
    fn parsed(text: &str) -> Vec<String> {
        fn walk(items: &[syn::Item], module: &str, out: &mut Vec<String>) {
            use syn::ext::IdentExt;
            for item in items {
                match item {
                    syn::Item::Fn(function) => {
                        let name = &function.sig.ident;
                        let at = name.span().start();
                        let name = name.unraw();
                        out.push(format!("{}:{} {module}/{name}", at.line, at.column));
                    }
                    syn::Item::Mod(syn::ItemMod {
                        ident,
                        content: Some((_, inner)),
                        ..
                    }) => {
                        let name = ident.unraw().to_string();
                        let path = if module.is_empty() {
                            name
                        } else {
                            format!("{module}::{name}")
                        };
                        walk(inner, &path, out);
                    }
                    _ => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&syn::parse_file(text).unwrap().items, "", &mut out);
        out
    }

    #[rstest]
    #[case::top_level("fn a() {}\npub async fn b() {}", &["1:3 /a", "2:13 /b"])]
    #[case::inline_modules(
        "mod v1 { fn a() {} pub mod admin { fn b() {} } fn c() {} } fn d() {}",
        &["1:12 v1/a", "1:38 v1::admin/b", "1:50 v1/c", "1:62 /d"]
    )]
    #[case::file_module("mod v1; fn a() {}", &["1:11 /a"])]
    #[case::raw_names("mod r#type { fn r#match() {} }", &["1:16 type/match"])]
    #[case::raw_keywords_declare_nothing("static r#fn: u8 = 1; use r#mod::a; fn b() {}", &["1:38 /b"])]
    #[case::nested_fns_are_no_module_fns(
        "fn a() { fn b() {} mod m { fn c() {} } } impl S { fn d() {} } trait T { fn e(); }",
        &["1:3 /a"]
    )]
    #[case::extern_block("extern \"C\" { fn a(); } extern \"C\" fn b() {}", &["1:37 /b"])]
    #[case::fn_pointers("type F = fn(u8) -> u8; const G: for<'a> fn(&'a u8) = g; fn g(_: &u8) {}", &["1:59 /g"])]
    #[case::macros("macro_rules! m { ($n:ident) => { fn $n() {} fn x() {} } } m!(fn y); m! { fn z() {} }", &[])]
    #[case::attributes("#[doc(fn a)] #[route(get, path = \"/fn b\")] pub async fn c() {}", &["1:56 /c"])]
    #[case::comments_and_strings("// fn a\n/* mod m { */ const S: &str = \"fn b\"; fn /* x */ c() {}", &["2:49 /c"])]
    #[case::byte_order_mark("\u{feff}fn a() {}", &["1:3 /a"])]
    #[case::windows_lines("//! docs\r\n\r\nmod m {\r\n    fn a() {}\r\n}\r\n", &["4:7 m/a"])]
    #[case::characters_not_bytes("/* 한글 */ fn a() {} fn 이름() {} fn b() {}", &["1:12 /a", "1:22 /이름", "1:33 /b"])]
    fn functions_are_placed_where_a_parse_places_them(
        #[case] text: &str,
        #[case] expected: &[&str],
    ) {
        assert_eq!(listed(text).unwrap(), expected);
        assert_eq!(parsed(text), expected, "the parse");
    }

    /// This crate's own sources, the largest real files at hand.
    #[test]
    fn own_sources_read_as_they_parse() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for file in [
            "lib.rs",
            "route_impl.rs",
            "source_tokens.rs",
            "macro_storage.rs",
            "route_impl/module_fns.rs",
            "route_impl/tests_item.rs",
        ] {
            let text = std::fs::read_to_string(src.join(file)).unwrap();
            assert_eq!(listed(&text).unwrap(), parsed(&text), "{file}");
        }
    }

    #[rstest]
    #[case::closed_twice("fn a() {} } fn b() {}")]
    #[case::closed_twice_at_the_end("fn a() {} }")]
    #[case::never_closed("fn a() {")]
    #[case::module_never_closed("mod m { fn a() {}")]
    #[case::unreadable("fn a() {} \"")]
    fn a_text_with_unmatched_brackets_is_not_read(#[case] text: &str) {
        assert_eq!(listed(text), None);
    }

    /// The names more than one module declares; the same module written twice
    /// (its `#[cfg]` twins) is one.
    #[rstest]
    #[case::one_module("fn a() {} fn a() {}", &[])]
    #[case::two_modules("mod v1 { fn a() {} fn b() {} } mod v2 { fn a() {} }", &["a"])]
    #[case::file_and_module("fn a() {} mod v1 { fn a() {} fn b() {} }", &["a"])]
    #[case::twins("#[cfg(x)] mod v1 { fn a() {} } #[cfg(not(x))] mod v1 { fn a() {} }", &[])]
    fn repeated_names(#[case] text: &str, #[case] expected: &[&str]) {
        let found = ModuleFns::read(text).unwrap().repeated;
        assert_eq!(
            found,
            expected.iter().map(|name| (*name).to_owned()).collect()
        );
    }

    /// Both readers give one answer for each name of the file, declared or
    /// passed to a macro, with and without a `mod` in the text, for a file
    /// only the parse can read, and for no file at all.
    #[test]
    fn a_name_is_placed_as_cron_places_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("routes.rs");
        for (text, readable) in [
            (
                "fn list() {}\nhandler!(show);\nimpl S { fn get() {} }",
                true,
            ),
            (
                "mod v1 { fn list() {} }\nhandler!(show);\nimpl S { fn get() {} }",
                true,
            ),
            // rustc's lexer takes U+2028 as white space; no module is read.
            (
                "mod v1 {\u{2028}fn list() {} }\nhandler!(show);\nimpl S { fn get() {} }",
                false,
            ),
        ] {
            std::fs::write(&path, text).unwrap();
            file_cache::bump_epoch();
            assert_eq!(module_fns(&path).unwrap().is_some(), readable, "{text}");
            for name in ["list", "show", "get", "list2"] {
                for (index, line) in text.lines().enumerate() {
                    for column in 0..=line.chars().count() {
                        let at = LineColumn {
                            line: index + 1,
                            column,
                        };
                        assert_eq!(
                            inline_module_of(Some(&path), name, at),
                            cron_impl::inline_module_of(path.to_str(), name, at),
                            "{name} at {at:?} of {text}"
                        );
                    }
                }
            }
        }
        assert!(may_repeat(&path, "list"), "unknown");
        std::fs::write(&path, "fn list() {}").unwrap();
        file_cache::bump_epoch();
        assert!(!may_repeat(&path, "list"));
        let at = LineColumn { line: 1, column: 3 };
        assert_eq!(inline_module_of(None, "list", at), None);
        let gone = dir.path().join("gone.rs");
        assert_eq!(inline_module_of(Some(&gone), "list", at), None);
        assert!(may_repeat(&gone, "list"));
    }
}
