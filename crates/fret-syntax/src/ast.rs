//! Typed views over the lossless tree.
use crate::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken};

pub trait AstNode: Sized {
    fn cast(node: SyntaxNode) -> Option<Self>;
    fn syntax(&self) -> &SyntaxNode;

    /// Contiguous documentation comment tokens above this syntax node.
    fn doc_comments(&self) -> Vec<SyntaxToken> {
        self.syntax().leading_doc_comments()
    }
}
macro_rules! views {($($name:ident),* $(,)?)=>{$(
    #[derive(Clone,Debug)]
    pub struct $name(SyntaxNode);
    impl AstNode for $name {
        fn cast(node:SyntaxNode)->Option<Self>{(node.kind()==SyntaxKind::$name).then_some(Self(node))}
        fn syntax(&self)->&SyntaxNode{&self.0}
    }
)*};}
views!(
    Module,
    FretHeader,
    Import,
    Enum,
    EnumCase,
    Struct,
    Field,
    Event,
    Forward,
    Out,
    Let,
    RootBlock,
    RootSpread,
    ExportPart,
    NestedStyle,
    Choreo,
    Edge,
    Handoff,
    MotionCue,
    MotionTarget,
    Track,
    TrackField,
    EventKey,
    Case,
    PredRun,
    TokenTree,
    TokenTreeGroup,
    FormatTree,
    TokenDefinition,
    TokenExport,
    TokenOverride,
    StyleFact,
    FocusEntry,
    Template,
    Param,
    Extern,
    State,
    Computed,
    Action,
    TypeExpr,
    Theme,
    LayerBlock,
    SharedStyle,
    InlineStyle,
    Frame,
    Keyframes,
    Keymap,
    Node,
    Ref,
    Actuals,
    Actual,
    RecordField,
    Pattern,
    ValueArm,
    Property,
    Binding,
    IfNode,
    MatchNode,
    NodeArm,
    ForNode,
    Slot,
    SlotArgs,
    SlotHeadArg,
    Provide,
    Consume,
    CommandContext,
    ContextEntry,
    On,
    Handler,
    IfHandler,
    SetOp,
    EmitOp,
    Writable,
    Selector,
    SelectorName,
    ClassSelector,
    StateSelector,
    PartTail,
    Attribute,
    PredFn,
    FlatSelector,
    Query,
    TokenPath,
    FmtString,
    BinaryExpr,
    PrefixExpr,
    PostfixField,
    PostfixIndex,
    CallExpr,
    ListExpr,
    RecordExpr,
    MatchExpr,
    TernaryExpr,
    ParenExpr,
    LiteralExpr,
    NameExpr,
    DirectiveAttachment,
    StandaloneBlock,
    StandaloneLeaf,
    OpaqueTree,
    Name,
    SurfaceKey,
    DirectivePayload,
    DirectiveField,
    Interpolation,
    PackageVisibility,
    ImportList,
    ImportItem,
    TypeParams,
    Turbofish,
    TypeAlias,
    ConstDecl,
    ContextDecl,
    FnDecl,
    FnParams,
    FnParam,
    PureBlock,
    NodeSelfMod,
    PayloadField,
    BindField,
    MatchHandler,
    HandlerArm,
    TuplePattern,
    PatArg,
    ListSpread,
);
pub fn children<'a, T: AstNode + 'a>(node: &'a SyntaxNode) -> impl Iterator<Item = T> + 'a {
    node.children().filter_map(T::cast)
}
pub fn child<T: AstNode>(node: &SyntaxNode) -> Option<T> {
    children(node).next()
}
pub fn token(node: &SyntaxNode, kind: SyntaxKind) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .find_map(|element| match element {
            SyntaxElement::Token(t) if t.kind() == kind => Some(t),
            _ => None,
        })
}
#[derive(Clone, Debug)]
pub struct Expr(SyntaxNode);
impl AstNode for Expr {
    fn cast(node: SyntaxNode) -> Option<Self> {
        matches!(
            node.kind(),
            SyntaxKind::BinaryExpr
                | SyntaxKind::PrefixExpr
                | SyntaxKind::PostfixField
                | SyntaxKind::PostfixIndex
                | SyntaxKind::CallExpr
                | SyntaxKind::ListExpr
                | SyntaxKind::RecordExpr
                | SyntaxKind::MatchExpr
                | SyntaxKind::TernaryExpr
                | SyntaxKind::ParenExpr
                | SyntaxKind::LiteralExpr
                | SyntaxKind::NameExpr
                | SyntaxKind::Query
                | SyntaxKind::Ref
                | SyntaxKind::FmtString
        )
        .then_some(Self(node))
    }
    fn syntax(&self) -> &SyntaxNode {
        &self.0
    }
}
impl Property {
    pub fn key(&self) -> Option<SurfaceKey> {
        child(self.syntax())
    }
    pub fn binding(&self) -> Option<Binding> {
        child(self.syntax())
    }
}
impl Binding {
    pub fn expression(&self) -> Option<Expr> {
        child(self.syntax())
    }
    pub fn writable(&self) -> Option<Writable> {
        child(self.syntax())
    }
}
impl Node {
    pub fn name(&self) -> Option<Name> {
        child(self.syntax())
    }
    pub fn reference(&self) -> Option<Ref> {
        child(self.syntax())
    }
    pub fn actuals(&self) -> Option<Actuals> {
        child(self.syntax())
    }
    pub fn properties(&self) -> impl Iterator<Item = Property> + '_ {
        children(self.syntax())
    }
}
impl BinaryExpr {
    pub fn operands(&self) -> impl Iterator<Item = Expr> + '_ {
        children(self.syntax())
    }
}
impl Module {
    pub fn templates(&self) -> impl Iterator<Item = Template> + '_ {
        children(self.syntax())
    }
}

/// A declaration or body member, with its concrete syntactic role available
/// through `syntax().kind()` and the corresponding typed wrapper.
#[derive(Clone, Debug)]
pub struct Item(SyntaxNode);
impl AstNode for Item {
    fn cast(node: SyntaxNode) -> Option<Self> {
        matches!(
            node.kind(),
            SyntaxKind::Import
                | SyntaxKind::Enum
                | SyntaxKind::Struct
                | SyntaxKind::TypeAlias
                | SyntaxKind::ConstDecl
                | SyntaxKind::ContextDecl
                | SyntaxKind::FnDecl
                | SyntaxKind::Event
                | SyntaxKind::Forward
                | SyntaxKind::Out
                | SyntaxKind::Let
                | SyntaxKind::RootBlock
                | SyntaxKind::NodeSelfMod
                | SyntaxKind::NestedStyle
                | SyntaxKind::Choreo
                | SyntaxKind::Template
                | SyntaxKind::Param
                | SyntaxKind::Extern
                | SyntaxKind::State
                | SyntaxKind::Computed
                | SyntaxKind::Action
                | SyntaxKind::Theme
                | SyntaxKind::LayerBlock
                | SyntaxKind::SharedStyle
                | SyntaxKind::InlineStyle
                | SyntaxKind::Keyframes
                | SyntaxKind::Keymap
                | SyntaxKind::Node
                | SyntaxKind::Property
                | SyntaxKind::IfNode
                | SyntaxKind::MatchNode
                | SyntaxKind::ForNode
                | SyntaxKind::Slot
                | SyntaxKind::Provide
                | SyntaxKind::Consume
                | SyntaxKind::CommandContext
                | SyntaxKind::On
                | SyntaxKind::StandaloneBlock
                | SyntaxKind::StandaloneLeaf
                | SyntaxKind::ErrorNode
        )
        .then_some(Self(node))
    }
    fn syntax(&self) -> &SyntaxNode {
        &self.0
    }
}
macro_rules! accessors {
    ($name:ident, $($method:ident -> $ty:ident),* $(,)?) => { impl $name { $(pub fn $method(&self)->Option<$ty> { child(self.syntax()) })* } };
}
macro_rules! iterators {
    ($name:ident, $($method:ident -> $ty:ident),* $(,)?) => { impl $name { $(pub fn $method(&self)->impl Iterator<Item=$ty>+'_ { children(self.syntax()) })* } };
}
accessors!(Import, selection -> ImportList);
iterators!(ImportList, items -> ImportItem);
accessors!(Template, name -> Name, type_params -> TypeParams);
accessors!(TypeAlias, name -> Name, type_params -> TypeParams, type_expr -> TypeExpr);
accessors!(Name, turbofish -> Turbofish);
iterators!(Turbofish, arguments -> TypeExpr);
accessors!(ConstDecl, type_expr -> TypeExpr, value -> Expr);
accessors!(ContextDecl, type_expr -> TypeExpr, default_value -> Expr);
accessors!(FnDecl, type_params -> TypeParams, parameters -> FnParams, return_type -> TypeExpr, expression -> Expr, pure_block -> PureBlock);
iterators!(FnParams, parameters -> FnParam);
accessors!(FnParam, type_expr -> TypeExpr);
accessors!(PureBlock, tail -> Expr);
iterators!(PureBlock, bindings -> Let);
accessors!(Param, type_expr -> TypeExpr, default_value -> Expr);
accessors!(Extern, type_expr -> TypeExpr);
accessors!(State, type_expr -> TypeExpr, initializer -> Expr);
accessors!(Computed, type_expr -> TypeExpr, expression -> Expr, pure_block -> PureBlock);
accessors!(Action, payload_type -> TypeExpr);
accessors!(Consume, type_expr -> TypeExpr, default_value -> Expr);
accessors!(Provide, expression -> Expr, writable -> Writable);
accessors!(TypeExpr, name -> Name);
accessors!(Slot, key -> SurfaceKey, arguments -> SlotArgs);
accessors!(SlotHeadArg, expression -> Expr, key -> SurfaceKey, reference -> Ref);
accessors!(Actual, binding -> Binding, expression -> Expr);
accessors!(CallExpr, name -> Name);
accessors!(Query, path -> TokenPath);
accessors!(NameExpr, name -> Name);
accessors!(ParenExpr, expression -> Expr);
accessors!(PrefixExpr, operand -> Expr);
accessors!(PostfixField, receiver -> Expr);
accessors!(NodeArm, pattern -> Pattern);
accessors!(NodeSelfMod, export_part -> ExportPart, root_spread -> RootSpread);
accessors!(RecordField, value -> Expr);
accessors!(ListSpread, value -> Expr);
accessors!(ValueArm, pattern -> Pattern, value -> Expr);
accessors!(On, event -> EventKey, handler -> Handler, emission -> EmitOp, set -> SetOp);
accessors!(SetOp, target -> Writable, value -> Expr);
accessors!(EmitOp, action -> Name);
accessors!(PartTail, key -> SurfaceKey);
accessors!(ClassSelector, key -> SurfaceKey);
accessors!(StateSelector, key -> SurfaceKey);
accessors!(Attribute, key -> SurfaceKey);
accessors!(Interpolation, expression -> Expr);
accessors!(DirectiveAttachment, key -> SurfaceKey, payload -> DirectivePayload);
accessors!(StandaloneLeaf, key -> SurfaceKey, payload -> DirectivePayload);
accessors!(StandaloneBlock, key -> SurfaceKey, payload -> DirectivePayload, opaque -> OpaqueTree);
iterators!(Module, items -> Item);
iterators!(Template, items -> Item, directives -> DirectiveAttachment);
iterators!(Node, items -> Item, directives -> DirectiveAttachment);
iterators!(Theme, items -> Item, directives -> DirectiveAttachment);
iterators!(LayerBlock, items -> Item);
iterators!(InlineStyle, selectors -> Selector, properties -> Property, items -> Item);
iterators!(SharedStyle, selectors -> Selector, properties -> Property, items -> Item);
iterators!(Keyframes, frames -> Frame);
iterators!(Slot, items -> Item);
iterators!(SlotArgs, arguments -> SlotHeadArg);
iterators!(Actuals, arguments -> Actual);
iterators!(IfNode, expressions -> Expr, items -> Item);
iterators!(MatchNode, scrutinees -> Expr, arms -> NodeArm);
iterators!(NodeArm, items -> Item, tuple_patterns -> TuplePattern);
iterators!(ForNode, expressions -> Expr, items -> Item);
iterators!(CommandContext, entries -> ContextEntry);
iterators!(ListExpr, elements -> Expr, spreads -> ListSpread);
iterators!(RecordExpr, fields -> RecordField);
iterators!(MatchExpr, scrutinees -> Expr, arms -> ValueArm);
iterators!(ValueArm, tuple_patterns -> TuplePattern);
iterators!(MatchHandler, scrutinees -> Expr, arms -> HandlerArm);
accessors!(HandlerArm, pattern -> Pattern, handler -> Handler, emission -> EmitOp, set -> SetOp);
iterators!(HandlerArm, tuple_patterns -> TuplePattern);
iterators!(TuplePattern, patterns -> Pattern);
iterators!(Case, arguments -> PatArg);
accessors!(PatArg, pattern -> Pattern);
impl Case {
    /// The binder or discard in a single positional variant payload.
    pub fn payload_binder(&self) -> Option<SyntaxToken> {
        let mut arguments = self.arguments();
        let argument = arguments.next()?;
        if arguments.next().is_some() {
            return None;
        }
        let case = argument.pattern()?.cases().next()?;
        let binder = if let Some(name) = child::<Name>(case.syntax()) {
            token(name.syntax(), SyntaxKind::Ident).filter(|token| {
                token
                    .text()
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_lowercase)
            })?
        } else {
            token(case.syntax(), SyntaxKind::Ident).filter(|token| token.text() == "_")?
        };
        (binder.range() == argument.syntax().range()).then_some(binder)
    }
}
iterators!(TernaryExpr, operands -> Expr);
iterators!(PostfixIndex, operands -> Expr);
iterators!(Selector, names -> SelectorName, classes -> ClassSelector, states -> StateSelector, attributes -> Attribute, predicates -> PredFn, parts -> PartTail);
iterators!(FlatSelector, names -> SelectorName, classes -> ClassSelector, states -> StateSelector, attributes -> Attribute);
iterators!(PredFn, alternatives -> FlatSelector);
iterators!(FmtString, interpolations -> Interpolation);
iterators!(DirectivePayload, expressions -> Expr, keys -> SurfaceKey, references -> Ref, opaque -> OpaqueTree);

iterators!(DirectivePayload, fields -> DirectiveField);
accessors!(DirectiveField, expression -> Expr, key -> SurfaceKey, record -> RecordExpr);
impl DirectiveField {
    pub fn name(&self) -> Option<SurfaceKey> {
        child(self.syntax())
    }
    pub fn string(&self) -> Option<SyntaxToken> {
        token(self.syntax(), SyntaxKind::String).or_else(|| token(self.syntax(), SyntaxKind::Raw))
    }
    pub fn number(&self) -> Option<SyntaxToken> {
        token(self.syntax(), SyntaxKind::NumCandidate)
    }
    pub fn value_token(&self) -> Option<SyntaxToken> {
        let mut after_colon = false;
        self.syntax().children_with_tokens().find_map(|e| match e {
            SyntaxElement::Token(t) if t.kind() == SyntaxKind::Colon => {
                after_colon = true;
                None
            }
            SyntaxElement::Token(t) if after_colon && !t.kind().is_trivia() => Some(t),
            _ => None,
        })
    }
}

accessors!(Enum, name -> Name, type_params -> TypeParams);
accessors!(Struct, name -> Name, type_params -> TypeParams);
accessors!(EnumCase, payload_type -> TypeExpr);
accessors!(Field, type_expr -> TypeExpr, default_value -> Expr);
accessors!(Event, payload_type -> TypeExpr);
accessors!(Out, type_expr -> TypeExpr, expression -> Expr, pure_block -> PureBlock);
accessors!(Let, type_expr -> TypeExpr, expression -> Expr);
accessors!(StyleFact, key -> SurfaceKey, type_expr -> TypeExpr);
accessors!(Choreo, expression -> Expr);
accessors!(MotionTarget, reference -> Ref);
accessors!(TrackField, expression -> Expr);
accessors!(NestedStyle, predicates -> PredRun);
iterators!(Enum, cases -> EnumCase);
iterators!(Struct, fields -> Field);
iterators!(Node, exported_parts -> ExportPart, root_blocks -> RootBlock, self_modifiers -> NodeSelfMod);
iterators!(RootBlock, properties -> Property);
iterators!(NestedStyle, items -> Item);
iterators!(Pattern, cases -> Case);
iterators!(Choreo, edges -> Edge);
iterators!(MotionTarget, tracks -> Track);
iterators!(Track, fields -> TrackField);
iterators!(Action, payload_fields -> PayloadField);
iterators!(Event, payload_fields -> PayloadField);
iterators!(EnumCase, payload_fields -> PayloadField);
accessors!(PayloadField, type_expr -> TypeExpr);
iterators!(On, binding_fields -> BindField);
impl On {
    /// The binder in a single positional event payload.
    pub fn payload_binder(&self) -> Option<SyntaxToken> {
        let mut fields = self.binding_fields();
        let field = fields.next()?;
        if fields.next().is_some() {
            return None;
        }
        let binder = token(field.syntax(), SyntaxKind::Ident)?;
        (binder.range() == field.syntax().range() && binder.text() != "_").then_some(binder)
    }
}
