use std::{collections::HashSet, fmt::Write, str::FromStr};

use super::{Role, SemanticsRole, SurfaceElement, SurfaceTree};
use crate::TestError;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Key(String),
    Id(String),
    Label(String),
    Role(SemanticsRole, Option<String>),
    AccessRole(Role, String),
    Part(String, String),
    Nth(usize),
}

/// A public semantic query. `>>` scopes to strict descendants and `nth=n` is zero-based.
/// String queries use the authored role names. Typed queries use AccessKit roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector(Vec<Step>);

impl Selector {
    pub fn by_role(role: Role, label: impl Into<String>) -> Self {
        Self(vec![Step::AccessRole(role, label.into())])
    }

    #[must_use]
    pub fn then(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    #[must_use]
    pub fn nth(mut self, index: usize) -> Self {
        self.0.push(Step::Nth(index));
        self
    }
}

impl FromStr for Selector {
    type Err = TestError;

    fn from_str(query: &str) -> Result<Self, Self::Err> {
        let mut steps = Vec::new();
        for segment in query.split(">>").map(str::trim) {
            let parse_error = || TestError::MalformedSelector(segment.chars().take(80).collect());
            if let Some(index) = segment.strip_prefix("nth=") {
                if steps.is_empty()
                    || matches!(steps.last(), Some(Step::Nth(_)))
                    || index.is_empty()
                    || !index.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(parse_error());
                }
                steps.push(Step::Nth(index.parse().map_err(|_| parse_error())?));
                continue;
            }
            let (kind, name) = segment.split_once(':').ok_or_else(parse_error)?;
            let name = name.trim();
            if name.is_empty() {
                return Err(parse_error());
            }
            let step = match kind {
                "key" => Step::Key(name.to_owned()),
                "id" => Step::Id(name.to_owned()),
                "label" => Step::Label(name.to_owned()),
                "role" => {
                    let (name, label) = if let Some((role, label)) = name.split_once('[') {
                        let label = label.strip_suffix(']').ok_or_else(parse_error)?;
                        if label.is_empty() || label.contains(['[', ']']) {
                            return Err(parse_error());
                        }
                        (role.trim(), Some(label.to_owned()))
                    } else {
                        (name, None)
                    };
                    let lower = name.to_ascii_lowercase();
                    let role = SemanticsRole::from_name(&lower).ok_or_else(parse_error)?;
                    Step::Role(role, label)
                }
                "part" => {
                    let (owner, part) = name.split_once("::").ok_or_else(parse_error)?;
                    if owner.trim().is_empty() || part.trim().is_empty() || part.contains(':') {
                        return Err(parse_error());
                    }
                    Step::Part(owner.trim().to_owned(), part.trim().to_owned())
                }
                _ => return Err(parse_error()),
            };
            steps.push(step);
        }
        Ok(Self(steps))
    }
}

impl SurfaceTree {
    /// Matches exactly one node or returns a bounded view of the relevant public elements.
    pub fn query(&self, selector: &Selector) -> Result<&SurfaceElement, TestError> {
        let mut matches = Vec::new();
        for (index, step) in selector.0.iter().enumerate() {
            if let Step::Nth(n) = step {
                let chosen = matches.get(*n).copied();
                matches.clear();
                matches.extend(chosen);
                continue;
            }
            let previous: HashSet<_> = matches.drain(..).collect();
            // The projection is in preorder, so a parent's match is known at each child.
            let mut restricted = vec![false; self.elements.len()];
            for (i, element) in self.elements.iter().enumerate() {
                restricted[i] = element.parent.is_some_and(|p| {
                    previous.contains(&p.index) || restricted.get(p.index) == Some(&true)
                });
                if (index == 0 || restricted[i]) && step.matches(element) {
                    matches.push(i);
                }
            }
        }
        match matches.as_slice() {
            &[index] => Ok(&self.elements[index]),
            _ => {
                let mut sample = String::new();
                let selected = if matches.is_empty() {
                    &self.elements[..self.elements.len().min(8)]
                } else {
                    &[]
                };
                for element in selected
                    .iter()
                    .chain(matches.iter().take(8).map(|&i| &self.elements[i]))
                {
                    let label = element.label.as_deref().unwrap_or_default();
                    let label: String = label.chars().take(48).collect();
                    let _ = writeln!(sample, "{:?} {label:?} {:?}", element.role, element.bounds);
                }
                let description = format!("{selector:?}").chars().take(240).collect();
                Err(TestError::SelectorMatch {
                    selector: description,
                    matches: matches.len(),
                    sample,
                })
            }
        }
    }
}

impl Step {
    fn matches(&self, element: &SurfaceElement) -> bool {
        let label = element.label.as_deref();
        match self {
            Self::Key(key) => element.key.as_deref() == Some(key),
            Self::Id(id) => element.test_id.as_deref() == Some(id),
            Self::Label(name) => label == Some(name),
            Self::Role(role, name) => {
                element.core_role == *role && name.as_deref().is_none_or(|name| label == Some(name))
            }
            Self::AccessRole(role, name) => element.role == *role && label == Some(name),
            Self::Part(owner, part) => element
                .part
                .as_ref()
                .is_some_and(|(key, name)| key == owner && name == part),
            Self::Nth(_) => false,
        }
    }
}
