//! Typed, source-backed views over the `@fret(1)` concrete syntax tree.
use crate::{BuiltinDirective, SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken};

pub trait AstNode: Sized {
    fn cast(node: SyntaxNode) -> Option<Self>;
    fn syntax(&self) -> &SyntaxNode;

    /// Contiguous documentation comments above this syntax node.
    fn doc_comments(&self) -> Vec<SyntaxToken> {
        self.syntax().leading_doc_comments()
    }

    fn visibility(&self) -> Option<PackageVisibility> {
        child(self.syntax())
    }

    fn deprecations(&self) -> impl Iterator<Item = DeclSuffix> + '_ {
        children(self.syntax())
    }
}

macro_rules! views {
    ($($name:ident),* $(,)?) => {$(
        #[derive(Clone, Debug)]
        pub struct $name(SyntaxNode);

        impl AstNode for $name {
            fn cast(node: SyntaxNode) -> Option<Self> {
                (node.kind() == K::$name).then_some(Self(node))
            }

            fn syntax(&self) -> &SyntaxNode { &self.0 }
        }
    )*};
}

views!(
    Module,
    FretHeader,
    TokenTree,
    TokenTreeGroup,
    FormatTree,
    PackageVisibility,
    Import,
    Reexport,
    ImportList,
    ImportItem,
    Enum,
    EnumCase,
    Struct,
    Field,
    TypeAlias,
    TypeExpr,
    TupleType,
    ParenType,
    TypeParams,
    TypeArgs,
    Turbofish,
    ConstDecl,
    ContextDecl,
    FnDecl,
    FnParams,
    FnParam,
    PureBlock,
    Tokens,
    TokenField,
    TokenGroup,
    TokenKey,
    Theme,
    ThemeField,
    ThemeGroup,
    Extern,
    Action,
    State,
    Computed,
    Let,
    PureAlias,
    LetPattern,
    LocalBind,
    PayloadDecl,
    PayloadField,
    Skin,
    SkinParam,
    SkinBody,
    SkinSpread,
    SkinLeafBody,
    PartSkin,
    Property,
    ModOverride,
    ModBody,
    ModPart,
    ModPartBody,
    WhenBlock,
    Keyframes,
    Frame,
    Choreo,
    Edge,
    EdgeStates,
    EdgeState,
    Handoff,
    MotionCue,
    MotionTarget,
    Track,
    TrackField,
    TrackOffset,
    Keymap,
    Component,
    CompParams,
    Param,
    WrapsClause,
    ComponentBody,
    Event,
    Out,
    Node,
    Ref,
    Actuals,
    Actual,
    RootSpread,
    Binding,
    Policy,
    Writable,
    PlaceField,
    PlaceIndex,
    ChannelTarget,
    PartSpec,
    NodeBody,
    OverridePart,
    ExportPart,
    FillSlot,
    FillArg,
    CommandContext,
    ContextEntry,
    ContextMask,
    Slot,
    SlotArgs,
    SlotHeadArg,
    Body,
    IfCond,
    IfLet,
    IfNode,
    ElseNode,
    MatchNode,
    NodeArm,
    ForNode,
    ForSource,
    VirtualOpt,
    Provide,
    Consume,
    On,
    EventKey,
    BindField,
    Handler,
    IfHandler,
    ElseHandler,
    MatchHandler,
    HandlerArm,
    SetOp,
    EmitOp,
    Pattern,
    Case,
    TuplePattern,
    DotCase,
    VariantName,
    PatArg,
    Directive,
    DirectiveAttachment,
    DirectivePayload,
    DeclSuffix,
    DeprecatedField,
    Query,
    TokenPath,
    SurfaceKey,
    Name,
    FmtString,
    Interpolation,
    BinaryExpr,
    PrefixExpr,
    PostfixField,
    PostfixIndex,
    CallExpr,
    Arg,
    ListExpr,
    ListSpread,
    RecordExpr,
    RecordField,
    RecordSpread,
    MatchExpr,
    ValueArm,
    TernaryExpr,
    ParenExpr,
    TupleExpr,
    LiteralExpr,
    NameExpr,
    DotEnum,
    Selector,
    SelectorName,
    ClassSelector,
    StateSelector,
    PartTail,
    Attribute,
    PredFn,
    FlatSelector,
);

/// A component declaration represents the template instantiated at each call site.
pub type Template = Component;
/// The syntactic place used for an assignment or binding.
pub type PlaceExpr = Writable;

pub fn children<'a, T: AstNode + 'a>(node: &'a SyntaxNode) -> impl Iterator<Item = T> + 'a {
    node.children().filter_map(T::cast)
}

pub fn child<T: AstNode>(node: &SyntaxNode) -> Option<T> {
    children(node).next()
}

fn direct_tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) => Some(token),
            SyntaxElement::Node(_) => None,
        })
}

pub fn token(node: &SyntaxNode, kind: K) -> Option<SyntaxToken> {
    direct_tokens(node).find(|token| token.kind() == kind)
}

fn word(node: &SyntaxNode, spelling: &str) -> bool {
    direct_tokens(node).any(|token| token.kind() == K::Ident && token.text() == spelling)
}

fn string_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    direct_tokens(node).find(|token| matches!(token.kind(), K::String | K::Raw))
}

macro_rules! accessors {
    ($name:ident, $($method:ident -> $ty:ident),+ $(,)?) => {
        impl $name { $(
            pub fn $method(&self) -> Option<$ty> { child(self.syntax()) }
        )+ }
    };
}

macro_rules! iterators {
    ($name:ident, $($method:ident -> $ty:ident),+ $(,)?) => {
        impl $name { $(
            pub fn $method(&self) -> impl Iterator<Item = $ty> + '_ { children(self.syntax()) }
        )+ }
    };
}

/// A declaration or block member. Cast to its concrete wrapper for its fields.
#[derive(Clone, Debug)]
pub struct Item(SyntaxNode);

impl AstNode for Item {
    fn cast(node: SyntaxNode) -> Option<Self> {
        matches!(
            node.kind(),
            K::Import
                | K::Reexport
                | K::Enum
                | K::Struct
                | K::TypeAlias
                | K::ConstDecl
                | K::ContextDecl
                | K::FnDecl
                | K::Tokens
                | K::Theme
                | K::Skin
                | K::Keyframes
                | K::Keymap
                | K::Extern
                | K::State
                | K::Action
                | K::Computed
                | K::PureAlias
                | K::Component
                | K::ModOverride
                | K::Directive
                | K::Event
                | K::Out
                | K::Choreo
                | K::Let
                | K::Provide
                | K::Consume
                | K::Node
                | K::IfNode
                | K::MatchNode
                | K::ForNode
                | K::Slot
                | K::On
                | K::WhenBlock
                | K::OverridePart
                | K::ExportPart
                | K::FillSlot
                | K::CommandContext
                | K::SetOp
                | K::EmitOp
                | K::IfHandler
                | K::MatchHandler
                | K::SkinSpread
                | K::PartSkin
                | K::Property
                | K::ModPart
        )
        .then_some(Self(node))
    }

    fn syntax(&self) -> &SyntaxNode {
        &self.0
    }
}

iterators!(Module, items -> Item, imports -> Import, reexports -> Reexport, components -> Component,
    templates -> Template, tokens -> Tokens, themes -> Theme, skins -> Skin, mod_overrides -> ModOverride);
accessors!(Module, header -> FretHeader);
impl FretHeader {
    pub fn revision(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::NumCandidate)
    }
}
impl PackageVisibility {
    pub fn is_package(&self) -> bool {
        word(self.syntax(), "package")
    }
}

accessors!(Import, selection -> ImportList, namespace_alias -> Name);
accessors!(Reexport, selection -> ImportList);
iterators!(ImportList, items -> ImportItem);
impl Import {
    pub fn source(&self) -> Option<SyntaxToken> {
        string_token(self.syntax())
    }
}
impl Reexport {
    pub fn source(&self) -> Option<SyntaxToken> {
        string_token(self.syntax())
    }
}
impl ImportItem {
    pub fn name(&self) -> Option<Name> {
        child(self.syntax())
    }
    pub fn alias(&self) -> Option<Name> {
        children(self.syntax()).nth(1)
    }
}
impl Name {
    pub fn segments(&self) -> impl Iterator<Item = SyntaxToken> + '_ {
        direct_tokens(self.syntax()).filter(|token| token.kind() == K::Ident)
    }
}
iterators!(Name, turbofishes -> Turbofish);
accessors!(Turbofish, arguments -> TypeArgs);
impl SurfaceKey {
    pub fn identifier(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident)
    }
}

accessors!(TypeAlias, name -> Name, type_params -> TypeParams, type_expr -> TypeExpr);
accessors!(TypeExpr, name -> Name, arguments -> TypeArgs, tuple -> TupleType, grouping -> ParenType);
impl TypeExpr {
    pub fn is_nullable(&self) -> bool {
        token(self.syntax(), K::Question).is_some()
    }
}
impl TypeParams {
    pub fn names(&self) -> impl Iterator<Item = SyntaxToken> + '_ {
        direct_tokens(self.syntax()).filter(|token| token.kind() == K::Ident)
    }
}
iterators!(TypeArgs, types -> TypeExpr, capabilities -> Name);
iterators!(TupleType, elements -> TypeExpr);
accessors!(ParenType, inner -> TypeExpr);

accessors!(Enum, name -> Name, type_params -> TypeParams);
iterators!(Enum, cases -> EnumCase);
accessors!(EnumCase, name -> Name, payload -> PayloadDecl);
accessors!(PayloadDecl, positional -> TypeExpr);
iterators!(PayloadDecl, fields -> PayloadField);
accessors!(PayloadField, key -> SurfaceKey, type_expr -> TypeExpr);
accessors!(Struct, name -> Name, type_params -> TypeParams);
iterators!(Struct, fields -> Field);
accessors!(Field, key -> SurfaceKey, type_expr -> TypeExpr, default_value -> Expr);
accessors!(ConstDecl, name -> Name, type_expr -> TypeExpr, value -> Expr);
accessors!(ContextDecl, name -> Name, type_expr -> TypeExpr, default_value -> Expr);
accessors!(FnDecl, name -> Name, type_params -> TypeParams, parameters -> FnParams,
    return_type -> TypeExpr, expression -> Expr, pure_block -> PureBlock);
iterators!(FnParams, parameters -> FnParam);
accessors!(FnParam, binder -> LocalBind, type_expr -> TypeExpr);
accessors!(PureBlock, tail -> Expr);
iterators!(PureBlock, bindings -> Let);

impl Tokens {
    pub fn name(&self) -> Option<Name> {
        child(self.syntax())
    }
    pub fn alias(&self) -> Option<Name> {
        children(self.syntax()).nth(1)
    }
}
iterators!(Tokens, fields -> TokenField, groups -> TokenGroup);
accessors!(TokenField, key -> TokenKey, type_expr -> TypeExpr, value -> Expr);
accessors!(TokenGroup, key -> TokenKey);
iterators!(TokenGroup, fields -> TokenField, groups -> TokenGroup);
impl TokenKey {
    pub fn spelling(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident).or_else(|| string_token(self.syntax()))
    }
}
impl Theme {
    pub fn name(&self) -> Option<Name> {
        child(self.syntax())
    }
    pub fn schema(&self) -> Option<Name> {
        children(self.syntax()).nth(1)
    }
    pub fn base(&self) -> Option<Name> {
        children(self.syntax()).nth(2)
    }
}
iterators!(Theme, fields -> ThemeField, groups -> ThemeGroup);
accessors!(ThemeField, key -> TokenKey, value -> Expr);
accessors!(ThemeGroup, key -> TokenKey);
iterators!(ThemeGroup, fields -> ThemeField, groups -> ThemeGroup);

accessors!(Extern, name -> Name, type_expr -> TypeExpr);
impl Extern {
    pub fn is_readonly(&self) -> bool {
        word(self.syntax(), "readonly")
    }
    pub fn is_secret(&self) -> bool {
        word(self.syntax(), "secret")
    }
    pub fn host_name(&self) -> Option<SyntaxToken> {
        string_token(self.syntax())
    }
}
accessors!(Action, name -> Name, payload -> PayloadDecl);
impl Action {
    pub fn host_name(&self) -> Option<SyntaxToken> {
        string_token(self.syntax())
    }
}
accessors!(State, name -> Name, type_expr -> TypeExpr, initializer -> Expr);
accessors!(Computed, name -> Name, type_expr -> TypeExpr, expression -> Expr, pure_block -> PureBlock);
accessors!(Let, pattern -> LetPattern, type_expr -> TypeExpr, expression -> Expr);
accessors!(PureAlias, pattern -> LetPattern, type_expr -> TypeExpr, expression -> Expr);
accessors!(LetPattern, binder -> LocalBind);
iterators!(LetPattern, elements -> LetPattern);
impl LocalBind {
    pub fn identifier(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident)
    }
}

accessors!(Skin, name -> Name, body -> SkinBody);
iterators!(Skin, parameters -> SkinParam);
accessors!(SkinParam, name -> Name, type_expr -> TypeExpr, default_value -> Expr);
iterators!(SkinBody, items -> Item);
accessors!(SkinSpread, name -> Name);
iterators!(SkinSpread, arguments -> Arg);
accessors!(PartSkin, key -> SurfaceKey, body -> SkinLeafBody);
iterators!(SkinLeafBody, items -> Item);
accessors!(Property, key -> SurfaceKey, value -> Expr);
accessors!(ModOverride, component -> Name, body -> ModBody);
iterators!(ModBody, parts -> ModPart);
accessors!(ModPart, key -> SurfaceKey, body -> ModPartBody);
iterators!(ModPartBody, items -> Item);
accessors!(WhenBlock, condition -> Expr);
iterators!(WhenBlock, items -> Item);

accessors!(Keyframes, name -> Name);
iterators!(Keyframes, frames -> Frame);
iterators!(Frame, properties -> Property, emissions -> EmitOp);
impl Frame {
    pub fn position(&self) -> Option<SyntaxToken> {
        direct_tokens(self.syntax())
            .find(|token| matches!(token.kind(), K::Ident | K::NumCandidate))
    }
}
accessors!(Choreo, name -> Name, condition -> Expr);
iterators!(Choreo, edges -> Edge);
impl Edge {
    pub fn from(&self) -> Option<EdgeStates> {
        child(self.syntax())
    }
    pub fn to(&self) -> Option<EdgeStates> {
        children(self.syntax()).nth(1)
    }
}
iterators!(Edge, handoffs -> Handoff, cues -> MotionCue, targets -> MotionTarget);
iterators!(EdgeStates, states -> EdgeState);
impl EdgeStates {
    pub fn is_wildcard(&self) -> bool {
        token(self.syntax(), K::Star).is_some()
    }
}
accessors!(EdgeState, name -> Name);
accessors!(Handoff, value -> DotEnum);
iterators!(MotionCue, arguments -> Arg);
accessors!(MotionCue, offset -> Expr);
accessors!(MotionTarget, reference -> Ref);
iterators!(MotionTarget, tracks -> Track);
accessors!(Track, frames -> Name, property -> SurfaceKey, offset -> TrackOffset);
iterators!(Track, fields -> TrackField);
accessors!(TrackField, value -> Expr);
impl TrackField {
    pub fn key(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident)
    }
}
accessors!(TrackOffset, value -> Expr);
accessors!(Keymap, name -> Name);
iterators!(Keymap, directives -> Directive);

accessors!(Component, name -> Name, type_params -> TypeParams, parameters -> CompParams,
    wraps -> WrapsClause, body -> ComponentBody);
impl Component {
    pub fn items(&self) -> impl Iterator<Item = Item> {
        self.body()
            .into_iter()
            .flat_map(|body| body.0.into_children().filter_map(Item::cast))
    }
}
iterators!(CompParams, parameters -> Param);
accessors!(Param, name -> Name, type_expr -> TypeExpr, default_value -> Expr, root_capabilities -> TypeArgs);
accessors!(WrapsClause, controller -> Name);
iterators!(ComponentBody, items -> Item);
accessors!(Event, name -> Name, payload -> PayloadDecl);
accessors!(Out, name -> Name, type_expr -> TypeExpr, expression -> Expr, pure_block -> PureBlock);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamMode {
    Input,
    Inout,
    RequiredInout,
    RootProps,
}
impl Param {
    pub fn mode(&self) -> ParamMode {
        if token(self.syntax(), K::Ellipsis).is_some() {
            ParamMode::RootProps
        } else if token(self.syntax(), K::Bang).is_some() {
            ParamMode::RequiredInout
        } else if word(self.syntax(), "inout") {
            ParamMode::Inout
        } else {
            ParamMode::Input
        }
    }
}

accessors!(Node, name -> Name, reference -> Ref, actuals -> Actuals, body -> NodeBody);
iterators!(Node, directives -> DirectiveAttachment, parts -> PartSpec);
impl Node {
    pub fn items(&self) -> impl Iterator<Item = Item> {
        self.body()
            .into_iter()
            .flat_map(|body| body.0.into_children().filter_map(Item::cast))
    }
}
iterators!(NodeBody, items -> Item);
impl Ref {
    pub fn name(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident)
    }
}
iterators!(Actuals, arguments -> Actual, spreads -> RootSpread);
accessors!(Actual, key -> SurfaceKey, binding -> Binding, expression -> Expr);
accessors!(Binding, expression -> Expr, writable -> Writable, policy -> Policy);
iterators!(Policy, choices -> SurfaceKey);
accessors!(Writable, root -> Name);
iterators!(Writable, fields -> PlaceField, indices -> PlaceIndex);
impl PlaceField {
    pub fn member(&self) -> Option<SyntaxToken> {
        member_token(self.syntax())
    }
}
accessors!(PlaceIndex, index -> Expr);
iterators!(ChannelTarget, places -> Writable);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingMode {
    Read,
    Write,
    Forward,
}
impl BindingMode {
    fn from_syntax(node: &SyntaxNode) -> Option<Self> {
        direct_tokens(node).find_map(|operator| {
            Some(match operator.kind() {
                K::Colon => Self::Read,
                K::Bind => Self::Write,
                K::BindForward => Self::Forward,
                _ => return None,
            })
        })
    }
}
impl Binding {
    pub fn mode(&self) -> Option<BindingMode> {
        BindingMode::from_syntax(self.syntax())
    }
}
accessors!(PartSpec, name -> SurfaceKey, capabilities -> TypeArgs);
impl PartSpec {
    pub fn is_exported(&self) -> bool {
        word(self.syntax(), "export")
    }
    pub fn inner_part(&self) -> Option<SurfaceKey> {
        children(self.syntax()).nth(1)
    }
}
accessors!(OverridePart, name -> SurfaceKey, body -> SkinLeafBody);
accessors!(ExportPart, name -> SurfaceKey, capabilities -> TypeArgs);
impl ExportPart {
    pub fn inner_part(&self) -> Option<SurfaceKey> {
        children(self.syntax()).nth(1)
    }
}
accessors!(FillSlot, name -> SurfaceKey, body -> Body);
iterators!(FillSlot, arguments -> FillArg);
accessors!(FillArg, key -> SurfaceKey, binder -> LocalBind);
impl FillArg {
    pub fn is_relay(&self) -> bool {
        word(self.syntax(), "true")
    }
}
accessors!(Slot, key -> SurfaceKey, arguments -> SlotArgs, body -> Body);
iterators!(SlotArgs, arguments -> SlotHeadArg);
accessors!(SlotHeadArg, expression -> Expr, key -> SurfaceKey, reference -> Ref, parameter -> Name);
impl SlotHeadArg {
    pub fn part(&self) -> Option<SurfaceKey> {
        children(self.syntax()).nth(1)
    }
    pub fn is_anchor(&self) -> bool {
        word(self.syntax(), "true")
    }
}
iterators!(CommandContext, entries -> ContextEntry, masks -> ContextMask);
accessors!(ContextEntry, key -> SurfaceKey, value -> Expr);
accessors!(ContextMask, key -> SurfaceKey);
iterators!(Body, items -> Item);

accessors!(IfCond, expression -> Expr, let_condition -> IfLet);
accessors!(IfLet, pattern -> Pattern, expression -> Expr);
accessors!(IfNode, condition -> IfCond, then_body -> Body, else_branch -> ElseNode);
iterators!(IfNode, directives -> DirectiveAttachment);
accessors!(ElseNode, if_node -> IfNode, body -> Body);
accessors!(MatchNode, scrutinee -> Expr);
iterators!(MatchNode, arms -> NodeArm, directives -> DirectiveAttachment);
accessors!(NodeArm, pattern -> Pattern, body -> Body);
iterators!(NodeArm, directives -> DirectiveAttachment);
accessors!(ForNode, source -> ForSource, body -> Body);
iterators!(ForNode, patterns -> LetPattern, directives -> DirectiveAttachment);
accessors!(ForSource, iterable -> Expr, virtualization -> DirectiveAttachment);
impl ForSource {
    pub fn key_expression(&self) -> Option<Expr> {
        children(self.syntax()).nth(1)
    }
}
accessors!(VirtualOpt, key -> SurfaceKey, value -> Expr);
accessors!(Provide, context -> Name, expression -> Expr, writable -> Writable);
impl Provide {
    /// The context binding mode, when the operator is present.
    pub fn binding_mode(&self) -> Option<BindingMode> {
        BindingMode::from_syntax(self.syntax())
    }
}
accessors!(Consume, context -> Name, type_expr -> TypeExpr, default_value -> Expr);
impl Consume {
    pub fn local_name(&self) -> Option<Name> {
        children(self.syntax()).nth(1)
    }
    pub fn is_inout(&self) -> bool {
        word(self.syntax(), "inout")
    }
}

accessors!(On, event -> EventKey, handler -> Handler, emission -> EmitOp, set -> SetOp);
iterators!(On, binding_fields -> BindField);
impl EventKey {
    pub fn identifier(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident)
    }
}
accessors!(BindField, key -> SurfaceKey, binder -> LocalBind);
impl BindField {
    pub fn is_rest(&self) -> bool {
        token(self.syntax(), K::Ellipsis).is_some()
    }
}
iterators!(Handler, items -> Item);
accessors!(IfHandler, condition -> IfCond, then_body -> Handler, else_branch -> ElseHandler);
accessors!(ElseHandler, if_handler -> IfHandler, body -> Handler);
accessors!(MatchHandler, scrutinee -> Expr);
iterators!(MatchHandler, arms -> HandlerArm);
accessors!(HandlerArm, pattern -> Pattern, handler -> Handler, emission -> EmitOp, set -> SetOp);
accessors!(SetOp, target -> Writable, value -> Expr);
accessors!(EmitOp, action -> Name, channel_target -> ChannelTarget, write_value -> Expr);
iterators!(EmitOp, arguments -> Arg);

iterators!(Pattern, cases -> Case);
accessors!(Case, tuple -> TuplePattern, binder -> LocalBind, dot_case -> DotCase, variant -> VariantName);
iterators!(Case, arguments -> PatArg);
iterators!(TuplePattern, elements -> Pattern);
iterators!(DotCase, arguments -> PatArg);
accessors!(PatArg, key -> SurfaceKey, pattern -> Pattern);
impl PatArg {
    pub fn is_rest(&self) -> bool {
        token(self.syntax(), K::Ellipsis).is_some()
    }
}

accessors!(Directive, attachment -> DirectiveAttachment);
accessors!(DirectiveAttachment, key -> SurfaceKey, payload -> DirectivePayload);
impl DirectiveAttachment {
    pub fn builtin(&self) -> Option<BuiltinDirective> {
        BuiltinDirective::from_name(self.key()?.identifier()?.text())
    }
}
accessors!(DeclSuffix, payload -> DirectivePayload);
accessors!(DirectivePayload, virtual_adapter -> Expr);
iterators!(DirectivePayload, arguments -> Arg, virtual_options -> VirtualOpt, deprecation_fields -> DeprecatedField);
accessors!(DeprecatedField, key -> SurfaceKey);
impl DeprecatedField {
    pub fn value(&self) -> Option<SyntaxToken> {
        string_token(self.syntax())
    }
}

macro_rules! alternatives {
    ($name:ident { $($variant:ident => $ty:ident),+ $(,)? }) => {
        #[derive(Clone, Debug)]
        pub enum $name { $($variant($ty)),+ }

        impl AstNode for $name {
            fn cast(node: SyntaxNode) -> Option<Self> {
                Some(match node.kind() {
                    $(K::$ty => Self::$variant($ty(node)),)+
                    _ => return None,
                })
            }

            fn syntax(&self) -> &SyntaxNode {
                match self { $(Self::$variant(node) => node.syntax()),+ }
            }
        }
    };
}

alternatives!(Expr {
    Binary => BinaryExpr,
    Prefix => PrefixExpr,
    Field => PostfixField,
    Index => PostfixIndex,
    Call => CallExpr,
    List => ListExpr,
    Record => RecordExpr,
    Match => MatchExpr,
    Ternary => TernaryExpr,
    Group => ParenExpr,
    Tuple => TupleExpr,
    Literal => LiteralExpr,
    Name => NameExpr,
    DotEnum => DotEnum,
    Token => Query,
    Handle => Ref,
    Format => FmtString,
});

alternatives!(RecordEntry { Field => RecordField, Spread => RecordSpread });
alternatives!(PropertyArgument { Argument => Actual, Spread => RootSpread });
alternatives!(PlaceProjection { Field => PlaceField, Index => PlaceIndex });
iterators!(Actuals, items -> PropertyArgument);
iterators!(Writable, projections -> PlaceProjection);

accessors!(NameExpr, name -> Name);
accessors!(CallExpr, name -> Name);
iterators!(CallExpr, arguments -> Arg);
accessors!(Arg, key -> SurfaceKey, value -> Expr);
iterators!(DotEnum, arguments -> Arg);
impl DotEnum {
    pub fn member(&self) -> Option<SyntaxToken> {
        member_token(self.syntax())
    }
}
impl DotCase {
    pub fn member(&self) -> Option<SyntaxToken> {
        member_token(self.syntax())
    }
}
impl EdgeState {
    pub fn value_token(&self) -> Option<SyntaxToken> {
        token(self.syntax(), K::Ident)
    }
}
impl Case {
    pub fn is_negative(&self) -> bool {
        token(self.syntax(), K::Minus).is_some()
    }
    pub fn literal(&self) -> Option<SyntaxToken> {
        literal_token(self.syntax())
    }
}
impl LiteralExpr {
    pub fn value(&self) -> Option<SyntaxToken> {
        literal_token(self.syntax())
    }
}
fn literal_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    direct_tokens(node).find(|token| {
        matches!(
            token.kind(),
            K::NumCandidate | K::String | K::Raw | K::Color | K::Ident
        )
    })
}
fn member_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    direct_tokens(node).find(|token| matches!(token.kind(), K::Ident | K::NumCandidate))
}

accessors!(Query, path -> TokenPath);
#[derive(Clone, Debug)]
pub enum TokenSegment {
    Field(SurfaceKey),
    StringIndex(SyntaxToken),
}
impl TokenPath {
    pub fn head(&self) -> impl Iterator<Item = SyntaxToken> + '_ {
        direct_tokens(self.syntax()).filter(|token| token.kind() == K::Ident)
    }
    pub fn segments(&self) -> impl Iterator<Item = TokenSegment> + '_ {
        self.syntax()
            .children_with_tokens()
            .filter_map(|element| match element {
                SyntaxElement::Node(node) => SurfaceKey::cast(node).map(TokenSegment::Field),
                SyntaxElement::Token(token) if matches!(token.kind(), K::String | K::Raw) => {
                    Some(TokenSegment::StringIndex(token))
                }
                _ => None,
            })
    }
}

accessors!(ParenExpr, expression -> Expr);
iterators!(TupleExpr, elements -> Expr);
iterators!(ListExpr, elements -> Expr, spreads -> ListSpread);
impl ListExpr {
    pub fn items(&self) -> impl Iterator<Item = ListItem> + '_ {
        children(self.syntax())
    }
}
#[derive(Clone, Debug)]
pub enum ListItem {
    Value(Expr),
    Spread(ListSpread),
}
impl AstNode for ListItem {
    fn cast(node: SyntaxNode) -> Option<Self> {
        if node.kind() == K::ListSpread {
            Some(Self::Spread(ListSpread(node)))
        } else {
            Expr::cast(node).map(Self::Value)
        }
    }
    fn syntax(&self) -> &SyntaxNode {
        match self {
            Self::Value(value) => value.syntax(),
            Self::Spread(spread) => spread.syntax(),
        }
    }
}
accessors!(ListSpread, value -> Expr);
iterators!(RecordExpr, items -> RecordEntry, fields -> RecordField, spreads -> RecordSpread);
accessors!(RecordField, key -> SurfaceKey, value -> Expr);
accessors!(RecordSpread, value -> Expr);
accessors!(MatchExpr, scrutinee -> Expr);
iterators!(MatchExpr, arms -> ValueArm);
accessors!(ValueArm, pattern -> Pattern, value -> Expr);
iterators!(TernaryExpr, operands -> Expr);
iterators!(BinaryExpr, operands -> Expr);
accessors!(PrefixExpr, operand -> Expr);
impl BinaryExpr {
    pub fn operator(&self) -> Option<SyntaxToken> {
        direct_tokens(self.syntax()).find(|token| {
            matches!(
                token.kind(),
                K::Plus
                    | K::Minus
                    | K::Star
                    | K::Slash
                    | K::Percent
                    | K::Lt
                    | K::Le
                    | K::Gt
                    | K::Ge
                    | K::EqEq
                    | K::NotEq
                    | K::And
                    | K::Or
                    | K::Coalesce
            )
        })
    }
}
impl PrefixExpr {
    pub fn operator(&self) -> Option<SyntaxToken> {
        direct_tokens(self.syntax()).find(|token| matches!(token.kind(), K::Bang | K::Minus))
    }
}
accessors!(PostfixField, receiver -> Expr);
impl PostfixField {
    pub fn is_optional(&self) -> bool {
        token(self.syntax(), K::QuestionDot).is_some()
    }
    pub fn member(&self) -> Option<SyntaxToken> {
        member_token(self.syntax())
    }
}
impl PostfixIndex {
    pub fn is_optional(&self) -> bool {
        token(self.syntax(), K::QuestionDot).is_some()
    }
    pub fn receiver(&self) -> Option<Expr> {
        child(self.syntax())
    }
    pub fn index(&self) -> Option<Expr> {
        children(self.syntax()).nth(1)
    }
}
iterators!(FmtString, interpolations -> Interpolation);
/// A source-backed segment of a format string.
#[derive(Clone, Debug)]
pub enum FmtPart {
    Text(SyntaxToken),
    /// A doubled brace or a backslash escape in its original spelling.
    Escape(SyntaxToken),
    Interpolation(Interpolation),
}
impl FmtString {
    /// Iterates the text, escapes, and interpolations in source order.
    pub fn parts(&self) -> impl Iterator<Item = FmtPart> + '_ {
        self.syntax()
            .children_with_tokens()
            .filter_map(|element| match element {
                SyntaxElement::Token(token) => match token.kind() {
                    K::FmtText => Some(FmtPart::Text(token)),
                    K::FmtEscape => Some(FmtPart::Escape(token)),
                    _ => None,
                },
                SyntaxElement::Node(node) => Interpolation::cast(node).map(FmtPart::Interpolation),
            })
    }
}
accessors!(Interpolation, expression -> Expr);
impl Interpolation {
    pub fn precision(&self) -> Option<u8> {
        token(self.syntax(), K::FmtPrecision)?
            .text()
            .strip_prefix('.')?
            .parse()
            .ok()
            .filter(|&value| value <= 18)
    }
}

iterators!(Selector, names -> SelectorName, classes -> ClassSelector, states -> StateSelector,
    attributes -> Attribute, predicates -> PredFn, parts -> PartTail);
iterators!(FlatSelector, classes -> ClassSelector, states -> StateSelector, attributes -> Attribute);
iterators!(PredFn, alternatives -> FlatSelector);
accessors!(PartTail, key -> SurfaceKey);
accessors!(ClassSelector, key -> SurfaceKey);
accessors!(StateSelector, key -> SurfaceKey);
accessors!(Attribute, key -> SurfaceKey);
