//! Where the types and the fns of a file sit: the inline modules around them,
//! and whether only a `cfg(test)` build has them.

use std::ops::Range;

use syn::parse::Parser as _;

use super::names::{Names, unraw};
use crate::collector::test_scope::{
    Position, attrs_test_harness, attrs_test_only, schema_derive_test_only,
};

/// An inline module (the file itself, for the first one).
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Module {
    name: String,
    /// The one it is written in (its own index, for the file).
    outer: usize,
    /// The lines of its braces.
    lines: Range<usize>,
    test_only: bool,
}

/// A type or a macro call of a file or of an inline module.
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Spot {
    /// Where the name of the type stands, or where the call starts.
    start: Position,
    /// Where the call ends (its start, for a type).
    end: Position,
    module: usize,
    test_only: bool,
}

/// A fn of a file or of an inline module.
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Function {
    /// Where its name stands.
    at: Position,
    /// Its name, unraw.
    name: String,
    module: usize,
    /// By an attribute of its own.
    test_only: bool,
    /// Where the file holds it from past its attributes to its body.
    head: Range<usize>,
}

/// The types, macro calls and fns of a file by position, with the inline module
/// each is written in. What a macro call expands to carries positions inside the
/// call (the name of a `schema_type!` DTO).
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(in crate::collector) struct Places {
    modules: Vec<Module>,
    /// In source order, so by position.
    spots: Vec<Spot>,
    /// In source order as well.
    functions: Vec<Function>,
    /// Where each `macro_rules!` starts and ends, also one that is written in the call of
    /// another macro (`cfg_if! { .. }`), in source order as well.
    definitions: Vec<(Position, Position)>,
}

/// What [`Places::at`] knows about a position.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(in crate::collector) struct Place {
    /// The inline modules around it, outermost first.
    pub(in crate::collector) modules: Vec<String>,
    /// Whether a test-only `cfg` gates it, by itself or around it.
    pub(in crate::collector) test_only: bool,
}

impl Places {
    /// The place of the type whose name stands at `position`, or of the macro
    /// call around it. `None` for any other position (a type written in a fn
    /// body), and where its line tells another module than its position does (a
    /// module that shares a line with what is beside it): readers that have the
    /// line alone take the module the line gives.
    pub(in crate::collector) fn at(&self, position: Position) -> Option<Place> {
        let after = self.spots.partition_point(|spot| spot.start <= position);
        let spot = self.spots[..after].last()?;
        if position > spot.end || self.module_on(position.0) != spot.module {
            return None;
        }
        let (modules, test_only) = self.around(spot.module);
        Some(Place {
            modules,
            test_only: test_only || spot.test_only,
        })
    }

    /// Whether `position` is in a `macro_rules!`: a token there says nothing of where the
    /// macro is called.
    pub(in crate::collector) fn in_macro_rules(&self, position: Position) -> bool {
        let definitions = &self.definitions;
        let after = definitions.partition_point(|(start, _)| *start <= position);
        let last = definitions[..after].last();
        last.is_some_and(|(_, end)| position < *end)
    }

    /// The inline modules whose braces' lines hold `line`, outermost first, as
    /// [`crate::schema_macro::module_scope::inline_chain_in`] gives them.
    pub(in crate::collector) fn modules_at(&self, line: usize) -> Vec<String> {
        self.around(self.module_on(line)).0
    }

    /// The path of the inline module that declares the fn `name` (unraw) whose
    /// name stands at `position`, empty at the top of the file; `None` when no
    /// such fn stands there.
    pub(in crate::collector) fn fn_module(&self, name: &str, position: Position) -> Option<String> {
        let function = self.function(name, position)?;
        Some(self.around(function.module).0.join("::"))
    }

    /// Whether only a `cfg(test)` build has the fn `name` (unraw) whose name
    /// stands at `position`: by an attribute of its own or, for one a macro call
    /// writes, by the place of the call.
    pub(in crate::collector) fn fn_test_only(&self, name: &str, position: Position) -> bool {
        let of_the_call = || self.at(position).is_some_and(|place| place.test_only);
        let function = self.function(name, position);
        function.map_or_else(of_the_call, |function| function.test_only)
    }

    /// Whether the fns `name` (unraw) of the file itself, whose content is `text`,
    /// are written alike up to their bodies, as `#[cfg]` twins often are.
    pub(in crate::collector) fn one_signature(&self, text: &str, name: &str) -> bool {
        let functions = self.functions.iter();
        let of_name = functions.filter(|it| it.module == 0 && it.name == name);
        let mut heads = of_name.map(|function| text.get(function.head.clone()));
        let first = heads.next().flatten();
        first.is_some() && heads.all(|head| head == first)
    }

    /// The fn `name` whose name stands at `position`.
    fn function(&self, name: &str, position: Position) -> Option<&Function> {
        let functions = &self.functions;
        let found = functions.binary_search_by(|function| function.at.cmp(&position));
        let function = &functions[found.ok()?];
        (function.name == name).then_some(function)
    }

    /// Whether more than one module declares a fn `name`. The same module written
    /// twice (its `#[cfg]` twins) is one.
    pub(in crate::collector) fn repeats_fn(&self, name: &str) -> bool {
        let of_name = self.functions.iter().filter(|it| it.name == name);
        let mut modules = of_name.map(|function| function.module);
        modules.next().is_some_and(|first| {
            modules.any(|other| first != other && self.around(first).0 != self.around(other).0)
        })
    }

    /// The names of `module` and of those around it, outermost first, and
    /// whether one of them is test-only.
    fn around(&self, mut module: usize) -> (Vec<String>, bool) {
        let mut names = Vec::new();
        let mut test_only = false;
        while module != 0 {
            let around = &self.modules[module];
            names.push(around.name.clone());
            test_only |= around.test_only;
            module = around.outer;
        }
        names.reverse();
        (names, test_only)
    }

    /// The innermost module whose braces' lines hold `line`, taking the first
    /// such module of each level.
    fn module_on(&self, line: usize) -> usize {
        let mut around = 0;
        // Every module stands after the one it is written in.
        for (index, module) in self.modules.iter().enumerate().skip(1) {
            if module.outer == around && module.lines.contains(&line) {
                around = index;
            }
        }
        around
    }
}

/// The positions of the characters of a text, each asked for past the last one.
pub(super) struct Lines<'a> {
    bytes: &'a [u8],
    /// How far lines are counted.
    at: usize,
    line: usize,
    line_start: usize,
}

impl<'a> Lines<'a> {
    /// Those of a text whose first line starts at `start`.
    pub(super) const fn new(text: &'a str, start: usize) -> Self {
        Self {
            bytes: text.as_bytes(),
            at: start,
            line: 1,
            line_start: start,
        }
    }

    /// The position of the character at `offset`.
    pub(super) fn position(&mut self, offset: usize) -> Position {
        let end = offset.min(self.bytes.len());
        while self.at < end {
            if self.bytes[self.at] == b'\n' {
                self.line += 1;
                self.line_start = self.at + 1;
            }
            self.at += 1;
        }
        let mut column = 0;
        let mut at = self.line_start;
        while at < end {
            // Not the second to last byte of a character.
            column += usize::from(self.bytes[at] & 0xc0 != 0x80);
            at += 1;
        }
        (self.line, column)
    }
}

/// Builds [`Places`] and [`Names`] in one pass over a text, every offset past the
/// last one.
pub(super) struct Collect<'a> {
    lines: Lines<'a>,
    /// The module being read.
    module: usize,
    places: Places,
    names: Names,
}

impl<'a> Collect<'a> {
    /// For a text whose first line starts at `start`.
    pub(super) fn new(text: &'a str, start: usize) -> Self {
        Self {
            lines: Lines::new(text, start),
            module: 0,
            places: Places {
                modules: vec![Module {
                    name: String::new(),
                    outer: 0,
                    lines: 0..usize::MAX,
                    test_only: false,
                }],
                spots: Vec::new(),
                functions: Vec::new(),
                definitions: Vec::new(),
            },
            names: Names::default(),
        }
    }

    /// Goes on in the inline module `name`, whose body starts at `start`, with
    /// its outer and its inner `attributes`; gives the module around it, for
    /// [`Self::leave`].
    pub(super) fn enter(&mut self, name: &str, attributes: [&str; 2], start: usize) -> usize {
        let (line, _) = self.lines.position(start);
        let outer = std::mem::replace(&mut self.module, self.places.modules.len());
        self.places.modules.push(Module {
            name: name.trim_start_matches("r#").to_owned(),
            outer,
            lines: line..line,
            test_only: test_only(attributes, false),
        });
        outer
    }

    /// Back to the module `outer` at the closing brace that stands at `end`.
    pub(super) fn leave(&mut self, outer: usize, end: usize) {
        let (line, _) = self.lines.position(end);
        self.places.modules[self.module].lines.end = line + 1;
        self.module = outer;
    }

    /// Notes the type (`is_type`) or the macro call at `span`, with the `macro_rules!` it
    /// is or holds.
    pub(super) fn item(
        &mut self,
        attributes: &str,
        span: Range<usize>,
        definitions: &[Range<usize>],
        is_type: bool,
    ) {
        let start = self.lines.position(span.start);
        for definition in definitions {
            let start = self.lines.position(definition.start);
            let end = self.lines.position(definition.end);
            self.places.definitions.push((start, end));
        }
        let end = self.lines.position(span.end);
        self.places.spots.push(Spot {
            start,
            end,
            module: self.module,
            test_only: test_only([attributes, ""], is_type),
        });
    }

    /// Notes the fn `name`, which starts at `start`, with its outer and its
    /// inner `attributes` and where the rest of it stands up to its body.
    pub(super) fn function(
        &mut self,
        attributes: [&str; 2],
        name: &str,
        start: usize,
        head: Range<usize>,
    ) {
        let at = self.lines.position(start);
        self.places.functions.push(Function {
            at,
            name: unraw(name),
            module: self.module,
            test_only: test_only(attributes, false),
            head,
        });
    }

    /// Notes that the module being read declares the type `name`.
    pub(super) fn declares(&mut self, name: &str) {
        if self.module == 0 {
            self.names.types.push(unraw(name));
        }
    }

    /// Notes what the `use` item binds that imports what `text` holds in `range`.
    pub(super) fn import(&mut self, text: &str, range: Range<usize>) {
        let (chain, _) = self.places.around(self.module);
        self.names.add_use(text, range, &chain);
    }

    /// Notes the `type` alias `name`.
    pub(super) fn alias(&mut self, name: &str) {
        let (chain, _) = self.places.around(self.module);
        self.names.add_alias(unraw(name), &chain);
    }

    pub(super) fn finish(self) -> (Places, Names) {
        (self.places, self.names)
    }
}

/// Whether the item with these outer and inner `attributes` exists in
/// `cfg(test)` builds alone: by a `cfg`, for a type also by the only derive of
/// `Schema` it has.
fn test_only([outer, inner]: [&str; 2], is_type: bool) -> bool {
    if !outer.contains("test") && !inner.contains("test") {
        return false;
    }
    let outer = syn::Attribute::parse_outer.parse_str(outer);
    let inner = syn::Attribute::parse_inner.parse_str(inner);
    let attributes = [outer.unwrap_or_default(), inner.unwrap_or_default()].concat();
    attrs_test_only(&attributes)
        || if is_type {
            schema_derive_test_only(&attributes)
        } else {
            attrs_test_harness(&attributes)
        }
}

#[cfg(test)]
pub(super) mod tests;
