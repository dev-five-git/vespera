//! What a rule reads of the function garde pastes it into, which a hidden
//! function does not have: the parse's answer ([`reads_garde`]).

use proc_macro2::{TokenStream, TokenTree};
use syn::ext::IdentExt;

use super::{Bound, literal_text};
use crate::tree_walk::{Node, Reader, walk};

/// Whether `rule` reads a name garde binds around it, returns from the
/// function around it or names its `Self::Context` ([`Captures`]).
pub(super) fn reads_garde(rule: &syn::Expr, bound: &Bound) -> bool {
    let mut captures = Captures {
        bound,
        shadows: Vec::new(),
        binding: false,
        closures: 0,
        found: false,
    };
    captures.read(Node::Expr(rule));
    captures.found
}

/// Whether `tokens` hold a `!` at any depth: a macro may be invoked there.
fn invokes(tokens: TokenStream) -> bool {
    tokens.into_iter().any(|tree| match tree {
        TokenTree::Punct(punct) => punct.as_char() == '!',
        TokenTree::Group(group) => invokes(group.stream()),
        _ => false,
    })
}

/// Whether an expression reads a name garde binds around it (a field, the
/// context, `self`), which a hidden function does not have. A name the rule
/// binds itself shadows garde's: a closure parameter in its body, a `let` to
/// the end of its block, a `for` pattern in its body. A pattern that may be
/// refuted (a `match` arm, `if let`, `let .. else`) is not read as a
/// binding, since there the name may be a constant of the module instead:
/// erring towards "it reads one" only costs the function. A macro's tokens
/// are read whole, the names in its string literals (`{name}`, as whole
/// words) included. It also finds what only the function garde pastes the
/// rule into gives it: a `return` outside a closure, `Self::Context`.
struct Captures<'a> {
    bound: &'a Bound,
    /// The names the rule has bound where the walk stands.
    shadows: Vec<String>,
    /// Whether the pattern being walked always binds its names.
    binding: bool,
    /// The closures around the walk: a `return` inside one returns from it.
    closures: usize,
    found: bool,
}

impl Captures<'_> {
    fn shadowed(&self, name: &str) -> bool {
        self.shadows.iter().any(|shadow| shadow == name)
    }

    fn name(&mut self, ident: &syn::Ident) {
        self.found |= self.bound.binds(ident) && !self.shadowed(&ident.unraw().to_string());
    }

    /// Reads unparsed tokens; `literals`: a macro may read names out of the
    /// string literals among them.
    fn tokens(&mut self, tokens: TokenStream, literals: bool) {
        for tree in tokens {
            match tree {
                // Unparsed: any `Context` may be `Self::Context`, any
                // `return` outside a closure may leave the function.
                TokenTree::Ident(ident) => {
                    self.found |= ident == "Context" || (self.closures == 0 && ident == "return");
                    self.name(&ident);
                }
                TokenTree::Group(group) => self.tokens(group.stream(), literals),
                TokenTree::Literal(literal) if literals => {
                    let text = literal_text(literal);
                    let read = self.bound.words(&text).any(|name| !self.shadowed(name));
                    self.found |= read;
                }
                TokenTree::Literal(_) | TokenTree::Punct(_) => {}
            }
        }
    }

    /// Walks `pat`, whose names are bindings for sure when `binding`.
    fn pattern(&mut self, pat: &syn::Pat, binding: bool) {
        let outer = std::mem::replace(&mut self.binding, binding);
        self.read(Node::Pat(pat));
        self.binding = outer;
    }

    // The initializer is read before the pattern binds.
    fn local(&mut self, local: &syn::Local) {
        let mut refutable = false;
        if let Some(init) = &local.init {
            self.read(Node::Expr(&init.expr));
            if let Some((_, diverge)) = &init.diverge {
                refutable = true;
                self.read(Node::Expr(diverge));
            }
        }
        self.pattern(&local.pat, !refutable);
    }

    fn expr(&mut self, expr: &syn::Expr) {
        match expr {
            syn::Expr::Closure(closure) => {
                let outer = self.shadows.len();
                for input in &closure.inputs {
                    self.pattern(input, true);
                }
                self.closures += 1;
                self.read(Node::Expr(&closure.body));
                self.closures -= 1;
                self.shadows.truncate(outer);
            }
            syn::Expr::ForLoop(looped) => {
                self.read(Node::Expr(&looped.expr));
                let outer = self.shadows.len();
                self.pattern(&looped.pat, true);
                self.read(Node::Block(&looped.body));
                self.shadows.truncate(outer);
            }
            syn::Expr::Let(condition) => {
                self.read(Node::Expr(&condition.expr));
                self.pattern(&condition.pat, false);
            }
            _ => {
                // Outside a closure a `return` leaves the function around the rule:
                // garde's `validate_into`, which returns `()`, not a `garde::Result`.
                self.found |= matches!(expr, syn::Expr::Return(_)) && self.closures == 0;
                walk(self, Node::Expr(expr));
            }
        }
    }

    /// `<T>::Context` (no `as Trait`): with `Self` for `T` it is
    /// `Self::Context` spelled as a qualified path, the associated type of
    /// garde's impl again. Any `T` counts: erring only costs the function.
    fn qualified(&mut self, qself: Option<&syn::QSelf>, path: &syn::Path) {
        let first = path.segments.first().map(|segment| &segment.ident);
        let bare = qself.is_some_and(|qself| qself.position == 0);
        self.found |= bare && first.is_some_and(|first| first == "Context");
    }
}

impl Reader<'_> for Captures<'_> {
    fn read(&mut self, node: Node<'_>) {
        match node {
            // An expression inside a pattern (a guard, a `const { .. }`) has its own
            // patterns: a `match` arm (walked by default: its pattern, guard included,
            // then its body) may be refuted. Tokens syn keeps unparsed are read like
            // a macro's; only a macro reads a string, and it is written with a `!`
            // (the scan, `plain_closure`, asks the same of the whole rule).
            Node::Expr(expr) => {
                if let syn::Expr::Verbatim(tokens) = expr {
                    self.tokens(tokens.clone(), invokes(tokens.clone()));
                }
                let outer = std::mem::replace(&mut self.binding, false);
                self.expr(expr);
                self.binding = outer;
                return;
            }
            Node::ExprPath(path) => {
                if path.qself.is_none()
                    && let Some(ident) = path.path.get_ident()
                {
                    self.name(ident);
                }
                self.qualified(path.qself.as_ref(), &path.path);
            }
            Node::Type(syn::Type::Path(path)) => self.qualified(path.qself.as_ref(), &path.path),
            Node::Pat(syn::Pat::Ident(pat)) if self.bound.binds(&pat.ident) => {
                if self.binding {
                    self.shadows.push(pat.ident.unraw().to_string());
                } else {
                    self.found = true;
                }
            }
            Node::Block(_) => {
                let outer = self.shadows.len();
                walk(self, node);
                self.shadows.truncate(outer);
                return;
            }
            Node::Stmt(syn::Stmt::Local(local)) => return self.local(local),
            // `Self::Context` is the associated type of garde's impl: the inherent
            // impl a hidden function sits in has none (E0223).
            Node::Path(path) => {
                let mut segments = path.segments.iter().map(|segment| &segment.ident);
                let own = segments.next().is_some_and(|first| first == "Self");
                self.found |= own && segments.next().is_some_and(|second| second == "Context");
            }
            // An item declared inside the rule sees no local of the function around
            // it; a `macro_rules!` body is expanded where it is invoked.
            Node::Macro(mac) | Node::Item(syn::Item::Macro(syn::ItemMacro { mac, .. })) => {
                return self.tokens(mac.tokens.clone(), true);
            }
            Node::Item(_) => return,
            _ => {}
        }
        walk(self, node);
    }
}
