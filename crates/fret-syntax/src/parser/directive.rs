use super::*;
use std::collections::HashSet;

macro_rules! builtins {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        /// The closed set of parenthesized `@fret(1)` directives.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum BuiltinDirective { $($variant),+ }

        impl BuiltinDirective {
            pub const ALL: [Self; 17] = [$(Self::$variant),+];

            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            pub fn from_name(name: &str) -> Option<Self> {
                Some(match name {
                    $($name => Self::$variant,)+
                    _ => return None,
                })
            }
        }
    };
}

builtins!(
    Virtual => "virtual",
    Container => "container",
    PortalHost => "portal_host",
    Portal => "portal",
    AnchorTo => "anchor_to",
    AttachTo => "attach_to",
    VisualFrom => "visual_from",
    Theme => "theme",
    Transition => "transition",
    Animation => "animation",
    Focus => "focus",
    InputSeat => "input_seat",
    Material => "material",
    Shortcut => "shortcut",
    Bounded => "bounded",
    Deprecated => "deprecated",
    Story => "story",
);

const VIRTUAL_OPTIONS: &[&str] = &[
    "extent",
    "row_extent",
    "col_extent",
    "capacity",
    "overscan",
    "rows",
    "cols",
    "frozen_rows",
    "frozen_cols",
    "when",
];
const DEPRECATED_FIELDS: &[&str] = &["note", "since", "replace_with"];

struct Signature {
    positional: std::ops::RangeInclusive<usize>,
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

impl BuiltinDirective {
    fn signature(self) -> Signature {
        use BuiltinDirective::*;
        let (positional, required, optional): (_, &[_], &[_]) = match self {
            Virtual => (1..=1, &[], VIRTUAL_OPTIONS),
            Container => (0..=0, &["axis"], &[]),
            PortalHost => (0..=0, &["space", "clip", "modal"], &[]),
            Portal => (0..=0, &["to"], &[]),
            AnchorTo => (
                1..=1,
                &[],
                &["placement", "collision", "behind", "offscreen"],
            ),
            AttachTo => (1..=1, &[], &["route"]),
            VisualFrom => (2..=usize::MAX, &[], &[]),
            Theme => (0..=0, &["apply"], &[]),
            Transition => (0..=0, &["prop", "duration"], &["curve"]),
            Animation => (
                0..=0,
                &["frames", "duration", "track"],
                &[
                    "curve",
                    "delay",
                    "restart",
                    "iterations",
                    "direction",
                    "fill",
                    "phase",
                    "reduced_motion",
                ],
            ),
            Focus => (
                0..=0,
                &[],
                &[
                    "up",
                    "down",
                    "left",
                    "right",
                    "unavailable",
                    "scope",
                    "remember",
                    "request",
                ],
            ),
            InputSeat | Story => (1..=1, &[], &[]),
            Material => (1..=1, &[], &["params"]),
            Shortcut => (2..=2, &[], &["route", "allow_in_text_input"]),
            Bounded => (0..=0, &["max"], &[]),
            Deprecated => (0..=0, &["note"], &["since", "replace_with"]),
        };
        Signature {
            positional,
            required,
            optional,
        }
    }

    fn allows(self, owner: Owner, standalone: bool) -> bool {
        use BuiltinDirective::*;
        let node = matches!(owner, Owner::Node | Owner::NodeHead);
        let skin = matches!(
            owner,
            Owner::Skin | Owner::Mod | Owner::Style | Owner::NodeWhen
        );
        match self {
            Virtual => false, // Parsed separately as a for source.
            Container | PortalHost | Portal | AnchorTo | AttachTo | VisualFrom | Theme | Focus
            | InputSeat => node,
            Transition | Animation | Material => node || skin,
            Shortcut => owner == Owner::Keymap && standalone,
            Bounded => owner == Owner::For && !standalone,
            Story => owner == Owner::Module && standalone,
            Deprecated => {
                matches!(
                    owner,
                    Owner::Declaration
                        | Owner::Theme
                        | Owner::Template
                        | Owner::Param
                        | Owner::Extern
                        | Owner::State
                        | Owner::Action
                        | Owner::Slot
                        | Owner::Keyframes
                        | Owner::Keymap
                ) && (!standalone || owner == Owner::Declaration)
            }
        }
    }
}

impl Parser<'_> {
    pub(super) fn decl_suffixes(&mut self) {
        while self.deprecated_head() {
            self.newlines();
            self.deprecation();
        }
    }

    fn deprecated_head(&self) -> bool {
        if self.exhausted() {
            return false;
        }
        let mut tokens = self.tokens.iter().copied();
        tokens
            .find(|token| !token.kind.is_trivia())
            .is_some_and(|token| token.kind == K::At)
            && tokens
                .find(|&token| self.visible(token))
                .is_some_and(|token| token.kind == K::Ident && self.text(token) == "deprecated")
    }

    fn deprecation(&mut self) {
        self.node(K::DeclSuffix, |p| {
            p.expect(K::At);
            p.key();
            p.node(K::DirectivePayload, |p| {
                let mut fields = HashSet::new();
                p.args(K::LParen, K::RParen, false, |p| {
                    p.node(K::DeprecatedField, |p| {
                        if let Some(field) = p.key() {
                            let name = p.text(field);
                            if !DEPRECATED_FIELDS.contains(&name) || !fields.insert(name) {
                                p.error_at(
                                    D::InvalidDirectiveArguments,
                                    field.range,
                                    "invalid or duplicate deprecation field",
                                );
                            }
                        }
                        p.expect_cont(K::Colon);
                        p.string();
                    });
                });
                if !fields.contains("note") {
                    p.error(D::InvalidDirectiveArguments, "@deprecated requires a note");
                }
            });
        });
    }

    pub(super) fn suffix(&mut self, owner: Owner) {
        self.directive_attachment(owner, false);
    }

    pub(super) fn standalone_directive(&mut self, owner: Owner) {
        self.node(K::Directive, |p| {
            p.directive_attachment(owner, true);
            p.leaf_end();
        });
    }

    pub(super) fn directive_fragment(&mut self, owner: Owner, standalone: bool) {
        if self.deprecated_head() {
            self.newlines();
            self.deprecation();
            if !BuiltinDirective::Deprecated.allows(owner, standalone) {
                self.error(
                    D::InvalidDirectiveTarget,
                    "@deprecated requires a contract declaration",
                );
            }
            if standalone {
                self.leaf_end();
            }
        } else if owner == Owner::VirtualFor && !standalone {
            self.virtual_source();
        } else if standalone {
            self.standalone_directive(owner);
        } else {
            self.suffix(owner);
        }
    }

    fn directive_name(&mut self) -> (LexToken, Option<BuiltinDirective>) {
        self.expect(K::At);
        let token = self.peek(0);
        let kind = if token.kind == K::Ident {
            BuiltinDirective::from_name(self.text(token))
        } else {
            None
        };
        self.key();
        if kind.is_none() {
            self.error_at(
                D::InvalidDirective,
                token.range,
                "unknown built-in directive",
            );
        }
        (token, kind)
    }

    fn directive_attachment(&mut self, owner: Owner, standalone: bool) {
        self.node(K::DirectiveAttachment, |p| {
            let (name, kind) = p.directive_name();
            if let Some(kind) = kind
                && !kind.allows(owner, standalone)
            {
                let code = if matches!(
                    owner,
                    Owner::Skin | Owner::Mod | Owner::Style | Owner::NodeWhen
                ) {
                    D::ForbiddenSkinDirective
                } else {
                    D::InvalidDirectiveTarget
                };
                p.error_at(
                    code,
                    name.range,
                    "directive is not permitted on this attachment target",
                );
            }
            // @virtual and @deprecated have their own field grammars at
            // their legal sites. Elsewhere we still recover typed Arg nodes.
            p.node(K::DirectivePayload, |p| {
                p.directive_arguments(kind, name.range)
            });
        });
    }

    fn directive_arguments(&mut self, kind: Option<BuiltinDirective>, range: TextRange) {
        let signature = kind.map(BuiltinDirective::signature);
        let mut fields = HashSet::new();
        let mut positional = 0;
        self.args(K::LParen, K::RParen, true, |p| {
            if let Some(field) = p.arg() {
                let name = p.text(field);
                if signature.as_ref().is_some_and(|signature| {
                    !signature.required.contains(&name) && !signature.optional.contains(&name)
                        || !fields.insert(name)
                }) {
                    p.error_at(
                        D::InvalidDirectiveArguments,
                        field.range,
                        "invalid or duplicate directive argument",
                    );
                }
            } else {
                positional += 1;
                if !fields.is_empty() {
                    p.error(
                        D::InvalidDirectiveArguments,
                        "positional directive arguments must precede named arguments",
                    );
                }
            }
        });
        if let Some(signature) = signature {
            if !signature.positional.contains(&positional) {
                self.error_at(
                    D::InvalidDirectiveArguments,
                    range,
                    "wrong number of positional directive arguments",
                );
            }
            for required in signature.required {
                if !fields.contains(required) {
                    self.error_at(
                        D::InvalidDirectiveArguments,
                        range,
                        &format!("missing directive field {required}"),
                    );
                }
            }
        }
    }

    pub(super) fn virtual_source(&mut self) {
        self.node(K::DirectiveAttachment, |p| {
            let (name, kind) = p.directive_name();
            if kind.is_some_and(|kind| kind != BuiltinDirective::Virtual) {
                p.error_at(
                    D::InvalidDirectiveTarget,
                    name.range,
                    "for source expects @virtual",
                );
            }
            p.node(K::DirectivePayload, |p| {
                let mut fields = HashSet::new();
                p.delimited(K::LParen, K::RParen, |p| {
                    p.expr();
                    if p.eat(K::Comma) {
                        p.list(K::RParen, false, |p| {
                            p.node(K::VirtualOpt, |p| {
                                if let Some(field) = p.key() {
                                    let name = p.text(field);
                                    if !VIRTUAL_OPTIONS.contains(&name) || !fields.insert(name) {
                                        p.error_at(
                                            D::InvalidDirectiveArguments,
                                            field.range,
                                            "invalid or duplicate @virtual option",
                                        );
                                    }
                                }
                                p.expect_cont(K::Colon);
                                p.expr();
                            });
                        });
                    }
                });
            });
        });
    }
}
