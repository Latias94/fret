//! Writable channels and forwarding across component boundaries.

use fret_syntax::ast::BindingMode;

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Writable,
    MaybeWritable,
    Value,
}

fn binders(node: &SyntaxNode) -> impl Iterator<Item = String> {
    node.descendants()
        .filter_map(ast::LocalBind::cast)
        .filter_map(|binder| {
            let identifier = binder.identifier()?;
            (identifier.text() != "_").then(|| identifier.text().to_owned())
        })
}

pub(in crate::typecheck) fn place_name(mut expression: Expr) -> Option<String> {
    loop {
        expression = match expression {
            Expr::Group(group) => group.expression()?,
            Expr::Field(field) if !field.is_optional() => field.receiver()?,
            Expr::Index(index) if !index.is_optional() => index.receiver()?,
            Expr::Name(value) => return value.name().map(name),
            _ => return None,
        };
    }
}

pub(super) struct Channels<'a, 'd> {
    pub(super) source: Source<'a>,
    pub(super) components: &'d Components,
    pub(super) diagnostics: &'d mut Vec<CompilerDiagnostic>,
    pub(super) scopes: Vec<BTreeMap<String, Channel>>,
}

impl Channels<'_, '_> {
    fn resolve(&self, name: &str) -> Channel {
        if let Some(channel) = self.scopes.iter().rev().find_map(|scope| scope.get(name)) {
            return *channel;
        }
        match self
            .source
            .resolve(name)
            .map(|(_, definition)| definition.clone())
        {
            Some(definition) if definition.kind() == K::State => Channel::Writable,
            Some(definition)
                if ast::Extern::cast(definition.clone())
                    .is_some_and(|value| !value.is_readonly()) =>
            {
                Channel::Writable
            }
            _ => Channel::Value,
        }
    }

    fn error(&mut self, node: &SyntaxNode, message: impl Into<String>) {
        self.source.error(self.diagnostics, "E407", node, message);
    }

    fn binding(
        &mut self,
        node: &SyntaxNode,
        mode: BindingMode,
        place: Option<ast::Writable>,
        expr: Option<Expr>,
    ) {
        match mode {
            BindingMode::Write => {
                if place
                    .and_then(|place| place.root())
                    .map(name)
                    .is_none_or(|root| self.resolve(&root) != Channel::Writable)
                {
                    self.error(node, "<=> requires an unconditionally writable place");
                }
            }
            BindingMode::Forward => {
                let mut tail = expr;
                while let Some(Expr::Binary(binary)) = tail.and_then(ungroup) {
                    if binary
                        .operator()
                        .is_none_or(|operator| operator.kind() != K::Coalesce)
                    {
                        break;
                    }
                    let mut operands = binary.operands();
                    let Some(head) = operands.next() else { break };
                    match place_name(head.clone()).map(|root| self.resolve(&root)) {
                        Some(Channel::Writable) => {
                            self.error(
                                head.syntax(),
                                "a writable channel makes the following ?? branch unreachable",
                            );
                            break;
                        }
                        Some(Channel::MaybeWritable) => tail = operands.next(),
                        _ => break, // The remaining expression is ordinary nullable coalescing.
                    }
                }
            }
            BindingMode::Read => {}
        }
    }

    fn call(&mut self, node: &ast::Node) {
        let callee = self
            .source
            .component(node)
            .and_then(|site| self.components.get(&site));
        let mut supplied = BTreeSet::new();
        for value in node.actuals().iter().flat_map(ast::Actuals::arguments) {
            let Some(binding) = value.binding() else {
                continue;
            };
            let Some(mode) = binding.mode() else { continue };
            if let Some(key) = key(value.key()) {
                let formal = callee.and_then(|callee| callee.params.get(&key));
                match formal {
                    Some(ParamMode::RequiredInout) if mode != BindingMode::Write => {
                        self.error(
                            binding.syntax(),
                            format!("required inout `{key}` accepts only <=>"),
                        );
                    }
                    Some(ParamMode::Input) if mode != BindingMode::Read => {
                        self.error(
                            binding.syntax(),
                            format!("input `{key}` accepts only a read binding"),
                        );
                    }
                    _ => {}
                }
                supplied.insert(key);
            }
            self.binding(
                binding.syntax(),
                mode,
                binding.writable(),
                binding.expression(),
            );
        }
        if let Some(callee) = callee {
            for (parameter, mode) in &callee.params {
                if *mode == ParamMode::RequiredInout && !supplied.contains(parameter) {
                    self.error(
                        node.syntax(),
                        format!("required inout `{parameter}` must be bound with <=>"),
                    );
                }
            }
        }
    }

    fn write_intent(&mut self, target: &ast::ChannelTarget) {
        let mut places = target.places().peekable();
        while let Some(place) = places.next() {
            match place.root().map(name).map(|root| self.resolve(&root)) {
                Some(Channel::Writable) if places.peek().is_some() => {
                    self.error(
                        place.syntax(),
                        "a writable channel makes the following ?? branch unreachable",
                    );
                    break;
                }
                Some(Channel::Writable | Channel::MaybeWritable) => {}
                _ => self.error(
                    place.syntax(),
                    "write_intent requires a writable or optional channel",
                ),
            }
        }
    }

    fn local(&mut self, name: String, channel: Channel) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, channel);
        }
    }

    pub(super) fn block(&mut self, body: &SyntaxNode, locals: impl IntoIterator<Item = String>) {
        self.scopes.push(
            locals
                .into_iter()
                .map(|name| (name, Channel::Value))
                .collect(),
        );
        for node in body.children() {
            self.walk(node);
        }
        self.scopes.pop();
    }

    fn walk(&mut self, node: SyntaxNode) {
        match node.kind() {
            K::Node => {
                if let Some(node) = ast::Node::cast(node) {
                    self.call(&node);
                    if let Some(body) = node.body() {
                        self.block(body.syntax(), []);
                    }
                }
            }
            K::Provide => {
                if let Some(provide) = ast::Provide::cast(node)
                    && let Some(mode) = provide.binding_mode()
                {
                    self.binding(
                        provide.syntax(),
                        mode,
                        provide.writable(),
                        provide.expression(),
                    );
                }
            }
            K::Consume => {
                if let Some(consume) = ast::Consume::cast(node)
                    && let Some(local) = consume.local_name()
                {
                    let channel = if consume.is_inout() {
                        Channel::MaybeWritable
                    } else {
                        Channel::Value
                    };
                    self.local(name(local), channel);
                }
            }
            K::Let => {
                if let Some(pattern) = ast::Let::cast(node).and_then(|value| value.pattern()) {
                    for binder in binders(pattern.syntax()) {
                        self.local(binder, Channel::Value);
                    }
                }
            }
            K::EmitOp => {
                if let Some(target) = ast::EmitOp::cast(node).and_then(|emit| emit.channel_target())
                {
                    self.write_intent(&target);
                }
            }
            K::Slot | K::ElseNode | K::ElseHandler | K::MatchNode | K::MatchHandler => {
                for child in node.children() {
                    self.walk(child);
                }
            }
            K::ForNode
            | K::IfNode
            | K::IfHandler
            | K::NodeArm
            | K::HandlerArm
            | K::FillSlot
            | K::On => {
                let locals: Vec<_> = node
                    .children()
                    .filter(|child| {
                        matches!(
                            child.kind(),
                            K::LetPattern | K::IfCond | K::Pattern | K::FillArg | K::BindField
                        )
                    })
                    .flat_map(|child| {
                        if let Some(condition) = ast::IfCond::cast(child.clone()) {
                            return condition
                                .let_condition()
                                .and_then(|value| value.pattern())
                                .map(|pattern| binders(pattern.syntax()).collect())
                                .unwrap_or_default();
                        }
                        binders(&child).collect::<Vec<_>>()
                    })
                    .collect();
                self.scopes.push(
                    locals
                        .into_iter()
                        .map(|name| (name, Channel::Value))
                        .collect(),
                );
                for child in node
                    .children()
                    .filter(|child| !matches!(child.kind(), K::ElseNode | K::ElseHandler))
                {
                    self.walk(child);
                }
                self.scopes.pop();
                for child in node
                    .children()
                    .filter(|child| matches!(child.kind(), K::ElseNode | K::ElseHandler))
                {
                    self.walk(child);
                }
            }
            K::Body | K::Handler => self.block(&node, []),
            _ => {}
        }
    }
}
