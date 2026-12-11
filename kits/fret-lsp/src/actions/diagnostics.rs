use std::collections::BTreeSet;

use fret_data::asset::AssetUri;
use fret_syntax::{
    SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{Arg, AstNode, TypeExpr},
};
use fret_tooling::{Applicability, ByteSpan, Diagnostic, Source, TextEdit, semantic::Location};

use crate::{
    index::Index,
    syntax::{ancestors, bytes, context, spelling, tokens},
};

use super::{Emission, Field, Payload, Signature};

const ARITY: &str = "action.payload-arity";
const FIELD: &str = "action.payload-field";
const SHAPE: &str = "action.payload-shape";
const TYPE: &str = "action.payload-type";

pub(crate) fn decorate(index: &Index, issue: &mut Diagnostic) -> Option<Location> {
    if !matches!(
        (issue.code, issue.message.as_str()),
        (
            "E205",
            "unknown action or event payload argument"
                | "missing action or event payload argument"
                | "expression type does not match its destination"
        ) | ("E207", "duplicate action or event payload argument")
    ) {
        return None;
    }
    let uri = AssetUri::new(&issue.uri).ok()?;
    let document = index.semantic(&uri)?;
    let source = index.source(&uri)?;
    if issue.version.as_deref() != Some(source.version()) {
        return None;
    }
    let node = context(document, issue.span.start);
    let emit = ancestors(&node).find(|node| node.kind() == K::EmitOp)?;
    if issue.span.end > bytes(emit.range()).end {
        return None;
    }
    let call = Emission::read(emit)?;
    let args_span = call.arguments?;
    let site = call.target_at(index, document)?;
    let declaration = site.syntax()?;
    let signature = Signature::read(site.index, &declaration)?;
    let args = call.args().collect::<Vec<_>>();
    if issue.message == "expression type does not match its destination"
        && !args.iter().any(|arg| {
            arg.value()
                .is_some_and(|value| spelling(value.syntax()).1 == issue.span)
        })
    {
        return None;
    }
    let mut report = Report {
        issue,
        source,
        emit,
        args_span,
    };
    match &signature.payload {
        Payload::Absent if !args.is_empty() => report.unexpected_payload(),
        Payload::Value(ty) => report.positional(&args, ty, signature.permits_null(index, ty)),
        Payload::Fields(fields) => {
            report.named(&args, fields, |ty| signature.permits_null(index, ty))
        }
        Payload::Absent => return None,
    }
    Some(Location {
        uri: site.index.uri().to_owned(),
        revision: site.index.revision().to_owned(),
        span: site.symbol().span,
    })
}

struct Report<'a> {
    issue: &'a mut Diagnostic,
    source: &'a Source,
    emit: &'a SyntaxNode,
    args_span: ByteSpan,
}

impl Report<'_> {
    fn describe(&mut self, code: &'static str, span: ByteSpan, message: impl Into<String>) {
        self.issue.code = code;
        self.issue.span = span;
        self.issue.message = message.into();
    }

    fn fix(
        &mut self,
        title: impl Into<String>,
        applicability: Applicability,
        edits: Vec<TextEdit>,
    ) {
        if let Ok(candidate) = self.source.apply(self.source.version(), &edits)
            && fret_syntax::parse(candidate.text()).is_ok()
        {
            self.issue.fix = Some(title.into());
            self.issue.applicability = Some(applicability);
            self.issue.edits = edits;
        }
    }

    fn remove_arguments(&mut self, title: &str, start: usize) {
        let span = ByteSpan {
            start,
            end: self.args_span.end,
        };
        if !has_comment(self.emit, span) {
            self.fix(title, Applicability::MaybeIncorrect, vec![edit(span, "")]);
        }
    }

    fn unexpected_payload(&mut self) {
        self.describe(
            ARITY,
            self.args_span,
            "This action takes no payload. Call it with empty parentheses to send `NoPayload`.",
        );
        self.remove_arguments("Remove the payload arguments", self.args_span.start);
    }

    fn positional(&mut self, args: &[Arg], ty: &TypeExpr, nullable: bool) {
        let label = spelling(ty.syntax()).0;
        match args {
            [] => {
                let span = insertion(self.args_span.end);
                self.describe(
                    ARITY,
                    span,
                    format!("This action requires one positional payload of type `{label}`."),
                );
                if nullable {
                    self.fix(
                        "Pass explicit null as the payload",
                        Applicability::MaybeIncorrect,
                        vec![edit(span, "null")],
                    );
                }
            }
            [arg] => {
                if let Some(key) = arg.key().and_then(|key| key.identifier())
                    && let Some(colon) = tokens(arg.syntax()).find(|token| token.kind() == K::Colon)
                {
                    let key = bytes(key.range());
                    let colon = bytes(colon.range());
                    self.describe(
                        SHAPE,
                        key,
                        format!("This action takes a positional `{label}` payload."),
                    );
                    self.fix(
                        "Use a positional payload",
                        Applicability::MachineApplicable,
                        vec![edit(key, ""), edit(colon, "")],
                    );
                } else {
                    self.expected_type(ty, None);
                }
            }
            [first, second, ..] => {
                self.describe(
                    ARITY,
                    spelling(second.syntax()).1,
                    format!("This action takes one positional payload of type `{label}`."),
                );
                if first.key().is_none() {
                    self.remove_arguments(
                        "Keep only the first payload argument",
                        first.syntax().range().end as usize,
                    );
                }
            }
        }
    }

    fn named(&mut self, args: &[Arg], fields: &[Field], nullable: impl Fn(&TypeExpr) -> bool) {
        let mut supplied = BTreeSet::new();
        let mut unknown = Vec::new();
        let mut expected_type = None;
        for (position, arg) in args.iter().enumerate() {
            let key = arg.key().and_then(|key| key.identifier());
            let field = if let Some(key) = &key {
                fields.iter().position(|field| field.name == key.text())
            } else {
                (position < fields.len()).then_some(position)
            };
            let Some(field) = field else {
                if let Some(key) = key {
                    unknown.push(key);
                    continue;
                }
                self.describe(
                    ARITY,
                    spelling(arg.syntax()).1,
                    format!("This action takes {} payload arguments.", fields.len()),
                );
                return;
            };
            if !supplied.insert(field) {
                self.describe(
                    FIELD,
                    key.map_or_else(|| spelling(arg.syntax()).1, |key| bytes(key.range())),
                    format!("Duplicate action payload field `{}`.", fields[field].name),
                );
                return;
            }
            let span = bytes(arg.syntax().range());
            if span.start <= self.issue.span.start && self.issue.span.end <= span.end {
                expected_type = fields.get(field);
            }
        }
        let missing = fields
            .iter()
            .enumerate()
            .filter_map(|(field, value)| (!supplied.contains(&field)).then_some(value))
            .collect::<Vec<_>>();
        if let Some(key) = unknown.first() {
            self.unknown_field(key, &missing, unknown.len());
        } else if !missing.is_empty() {
            self.missing_fields(&missing, args, nullable);
        } else if let Some(field) = expected_type {
            self.expected_type(&field.ty, Some(&field.name));
        } else {
            self.issue.code = TYPE;
        }
    }

    fn unknown_field(&mut self, key: &SyntaxToken, missing: &[&Field], unknown: usize) {
        let span = bytes(key.range());
        let expected = if missing.is_empty() {
            String::new()
        } else {
            format!(" Missing fields {}.", labels(missing.iter().copied()))
        };
        self.describe(
            FIELD,
            span,
            format!("Unknown action payload field `{}`.{expected}", key.text()),
        );
        if let [field] = missing
            && unknown == 1
        {
            self.fix(
                format!("Rename payload field to `{}`", field.name),
                Applicability::MaybeIncorrect,
                vec![edit(span, &field.name)],
            );
        }
    }

    fn missing_fields(
        &mut self,
        fields: &[&Field],
        args: &[Arg],
        nullable: impl Fn(&TypeExpr) -> bool,
    ) {
        let span = insertion(self.args_span.end);
        self.describe(
            ARITY,
            span,
            format!(
                "Missing action payload fields {}.",
                labels(fields.iter().copied())
            ),
        );
        if fields.iter().all(|field| nullable(&field.ty)) {
            let last = args.last().map_or(self.args_span.start, |arg| {
                arg.syntax().range().end as usize
            });
            let comma = tokens(self.emit)
                .any(|token| token.kind() == K::Comma && token.range().start as usize >= last);
            let prefix = if args.is_empty() {
                ""
            } else if comma {
                " "
            } else {
                ", "
            };
            let fields = fields
                .iter()
                .map(|field| format!("{}: null", field.name))
                .collect::<Vec<_>>()
                .join(", ");
            self.fix(
                "Pass explicit null for the missing fields",
                Applicability::MaybeIncorrect,
                vec![edit(span, format!("{prefix}{fields}"))],
            );
        }
    }

    fn expected_type(&mut self, ty: &TypeExpr, field: Option<&str>) {
        let subject = field.map_or_else(
            || "The positional payload".to_owned(),
            |field| format!("Field `{field}`"),
        );
        let ty = spelling(ty.syntax()).0;
        self.issue.code = TYPE;
        self.issue
            .message
            .push_str(&format!("\n{subject} requires `{ty}`."));
    }
}

fn labels<'a>(fields: impl Iterator<Item = &'a Field>) -> String {
    fields
        .map(|field| format!("`{}: {}`", field.name, spelling(field.ty.syntax()).0))
        .collect::<Vec<_>>()
        .join(", ")
}

fn insertion(byte: usize) -> ByteSpan {
    ByteSpan {
        start: byte,
        end: byte,
    }
}

fn edit(span: ByteSpan, replacement: impl Into<String>) -> TextEdit {
    TextEdit {
        start: span.start,
        end: span.end,
        replacement: replacement.into(),
    }
}

fn has_comment(node: &SyntaxNode, span: ByteSpan) -> bool {
    node.descendants().any(|node| {
        node.children_with_tokens().any(|element| {
            let SyntaxElement::Token(token) = element else {
                return false;
            };
            let range = bytes(token.range());
            span.start < range.end
                && range.start < span.end
                && matches!(
                    token.kind(),
                    K::LineComment | K::BlockComment | K::DocComment
                )
        })
    })
}
