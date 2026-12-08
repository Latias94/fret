use super::*;

// An open domain is represented by None. Join at control-flow merges so
// independent predicates need no cross-product to prove a finite result.
type Values = Option<Vec<UiValue>>;
type Stack = SmallVec<[Values; 8]>;

impl CompiledExpr {
    pub(crate) fn finite_values(
        &self,
        read: impl Fn(PathId) -> Values,
        spend: impl Fn(usize) -> bool,
    ) -> Values {
        Finite { read, spend }.expression(self, &[])
    }
}

struct Finite<R, B> {
    read: R,
    spend: B,
}

impl<R, B> Finite<R, B>
where
    R: Fn(PathId) -> Values,
    B: Fn(usize) -> bool,
{
    fn expression(&self, expression: &CompiledExpr, locals: &[Values]) -> Values {
        if !(self.spend)(1) {
            return None;
        }
        match expression {
            Direct(path) => (self.read)(*path),
            Format(code) => self.format(&code.0.ops, locals),
            StackOps(code) => self.stack(&code.0.ops, locals),
            Localize { .. } => None,
        }
    }

    fn operand(&self, op: &ExprOp, locals: &[Values]) -> Values {
        match op {
            Path(path) => (self.read)(*path),
            Literal(value) => Some(vec![value.clone()]),
            MatchPayload(depth, _) => locals.iter().rev().nth(*depth)?.clone(),
            Nested(expression) => self.expression(expression, locals),
            _ => None,
        }
    }

    fn format(&self, ops: &[ExprOp], locals: &[Values]) -> Values {
        let mut values = Some(vec!["".into()]);
        let mut segments = ops.iter();
        while let Some(op) = segments.next() {
            let (op, precision) = match op {
                FormatPrecision(precision) => (segments.next()?, Some(usize::from(*precision))),
                op => (op, None),
            };
            let segment = self.operand(op, locals);
            values = self.product(&[values, segment], |parts| {
                let prefix = parts[0].as_str()?;
                let suffix = format_segment(&parts[1], precision)?;
                (self.spend)(1 + (prefix.len() + suffix.len()) / 64)
                    .then(|| vec![format!("{prefix}{suffix}").into()])
            });
            values.as_ref()?;
        }
        values
    }

    fn stack(&self, ops: &[ExprOp], locals: &[Values]) -> Values {
        let mut pending = FxHashMap::default();
        pending.insert(0, Stack::new());
        for (cursor, op) in ops.iter().enumerate() {
            if !(self.spend)(1) {
                return None;
            }
            let Some(mut stack) = pending.remove(&cursor) else {
                continue;
            };
            let next = cursor + 1;
            let value = match op {
                Jump(target) => {
                    self.merge(&mut pending, *target, stack)?;
                    continue;
                }
                JumpIfFalse(target) => {
                    let condition = stack.pop()?;
                    if condition
                        .as_ref()
                        .is_none_or(|set| set.contains(&Bool(false)))
                    {
                        self.merge(&mut pending, *target, stack.clone())?;
                    }
                    if condition
                        .as_ref()
                        .is_none_or(|set| set.contains(&Bool(true)))
                    {
                        self.merge(&mut pending, next, stack)?;
                    }
                    continue;
                }
                JumpIfNotNull(target) => {
                    let primary = stack.pop()?;
                    if primary.as_ref().is_none_or(|set| set.contains(&Null)) {
                        self.merge(&mut pending, next, stack.clone())?;
                    }
                    let nonnull = primary.map(|mut set| {
                        set.retain(|value| *value != Null);
                        set
                    });
                    if nonnull.as_ref().is_none_or(|set| !set.is_empty()) {
                        stack.push(nonnull);
                        self.merge(&mut pending, *target, stack)?;
                    }
                    continue;
                }
                Try(target) => {
                    self.merge(&mut pending, *target, stack.clone())?;
                    stack.push(self.operand(ops.get(next)?, locals));
                    self.merge(&mut pending, next + 1, stack)?;
                    continue;
                }
                Path(_) | Literal(_) | Nested(_) | Metric(_) | MatchPayload(..) | NodeRef(..)
                | ScopedNodeRef(_) => self.operand(op, locals),
                op => {
                    let start = stack.len().checked_sub(op.arity())?;
                    let result = self.operation(op, &stack[start..], locals);
                    stack.truncate(start);
                    result
                }
            };
            stack.push(value);
            self.merge(&mut pending, next, stack)?;
        }
        pending.remove(&ops.len())?.pop()?
    }

    fn operation(&self, op: &ExprOp, inputs: &[Values], locals: &[Values]) -> Values {
        match op {
            Scope(scope, _) => {
                let mut inner = locals.to_vec();
                inner.extend(
                    inputs
                        .iter()
                        .zip(scope.keep.iter())
                        .filter(|(_, keep)| **keep)
                        .map(|(value, _)| value.clone()),
                );
                for (keep, binding) in &scope.bindings {
                    if *keep {
                        inner.push(self.expression(binding, &inner));
                    }
                }
                self.expression(&scope.tail, &inner)
            }
            Match(table) if inputs.iter().all(Option::is_some) => self.product(inputs, |args| {
                if !(self.spend)(table.comparison_count()) {
                    return None;
                }
                let (branch, selected) = table.select(args).ok()?;
                let mut inner = locals.to_vec();
                inner.extend(
                    selected
                        .values
                        .into_iter()
                        .map(|value| Some(vec![value.clone()])),
                );
                self.expression(branch, &inner)
            }),
            Match(table) => {
                let mut result = Some(Vec::new());
                for (pattern, branch) in table.program.names.iter().zip(table.branches()) {
                    let mut inner = locals.to_vec();
                    for slot in 0..pattern.bindings().len() {
                        let mut columns = pattern.direct_captures(slot);
                        let value = columns.next().and_then(|column| inputs[column].as_ref());
                        inner.push(
                            value
                                .filter(|value| {
                                    columns.all(|column| inputs[column].as_ref() == Some(*value))
                                })
                                .cloned(),
                        );
                    }
                    let values = self.expression(branch, &inner)?;
                    self.union(&mut result, Some(values))?;
                }
                result
            }
            _ if inputs.iter().any(Option::is_none) => {
                let kinds = SmallVec::<[_; 8]>::from_iter(
                    inputs
                        .iter()
                        .map(|value| value.as_ref()?.first().map(ValueKind::from)),
                );
                (op.result_kind(&kinds) == Some(ValueKind::Bool))
                    .then(|| vec![Bool(false), Bool(true)])
            }
            _ => {
                let mut scratch = EvalScratch::default();
                self.product(inputs, |args| {
                    let mut ops: Ops = args.iter().cloned().map(Literal).collect();
                    ops.push(op.clone());
                    let expr = CompiledExpr::stack(ops);
                    Some(vec![expr.evaluate(&[], None, &mut scratch, None)])
                })
            }
        }
    }

    fn product(&self, inputs: &[Values], mut evaluate: impl FnMut(&[UiValue]) -> Values) -> Values {
        let domains: SmallVec<[_; 8]> =
            inputs.iter().map(Option::as_deref).collect::<Option<_>>()?;
        let mut result = Some(Vec::new());
        if domains.iter().any(|domain| domain.is_empty()) {
            return result;
        }
        let mut indices = SmallVec::<[usize; 8]>::from_elem(0, domains.len());
        loop {
            if !(self.spend)(1 + indices.len()) {
                return None;
            }
            let args: SmallVec<[_; 8]> = domains
                .iter()
                .zip(&indices)
                .map(|(domain, &index)| domain[index].clone())
                .collect();
            let values = evaluate(&args)?;
            self.union(&mut result, Some(values))?;
            let Some(column) = (0..indices.len()).rfind(|&i| indices[i] + 1 < domains[i].len())
            else {
                return result;
            };
            indices[column] += 1;
            indices[column + 1..].fill(0);
        }
    }

    fn merge(
        &self,
        pending: &mut FxHashMap<usize, Stack>,
        target: usize,
        stack: Stack,
    ) -> Option<()> {
        use std::collections::hash_map::Entry;
        match pending.entry(target) {
            Entry::Vacant(entry) => {
                entry.insert(stack);
            }
            Entry::Occupied(mut entry) => {
                let previous = entry.get_mut();
                if previous.len() != stack.len() {
                    return None;
                }
                for (old, new) in previous.iter_mut().zip(stack) {
                    self.union(old, new)?;
                }
            }
        }
        Some(())
    }

    fn union(&self, left: &mut Values, right: Values) -> Option<()> {
        match (left.as_mut(), right) {
            (Some(left), Some(right)) => {
                for value in right {
                    if !(self.spend)(1 + left.len()) {
                        return None;
                    }
                    if !left.contains(&value) {
                        left.push(value);
                    }
                }
            }
            (_, None) => *left = None,
            _ => {}
        }
        Some(())
    }
}
