use std::collections::{BTreeMap, BTreeSet};

use fret_data::asset::AssetUri;

use crate::{ByteSpan, EditError, TextEdit};

use super::{
    Kind, Location, SemanticIndex, compatible,
    document::{Role, Site, identifier_char},
    intersects, tail,
};

/// Version-independent edit plan for the indexed snapshots. The protocol adapter attaches
/// document versions and enforces which sources are writable.
#[derive(Debug)]
pub struct RenamePlan {
    pub edits: BTreeMap<AssetUri, Vec<TextEdit>>,
    pub moved_file: Option<(AssetUri, AssetUri)>,
}

#[derive(Debug, thiserror::Error)]
pub enum RenameError {
    #[error("no authored symbol at the requested position")]
    Unresolved,
    #[error("invalid name `{0}`")]
    InvalidName(String),
    #[error("the rename would change the resolution of an existing symbol")]
    Conflict,
    #[error("cannot rename across incomplete source `{0}`")]
    Incomplete(String),
    #[error(transparent)]
    Edit(#[from] EditError),
}

impl SemanticIndex {
    pub fn prepare_rename(&self, uri: &AssetUri, byte: usize) -> Option<ByteSpan> {
        let (_, site) = self.site_at(uri, byte)?;
        let resolved = self.resolver(uri).resolve(site);
        if resolved.locations.is_empty() {
            return None;
        }
        if site.kind == Kind::Import {
            return self.import_basename(uri, site);
        }
        unique(site.kind, &resolved.locations).then_some(resolved.span)
    }

    /// Plans an identifier or import filename rename. Re-resolves the affected project with the
    /// candidate revisions so existing usages cannot silently bind to a different declaration.
    pub fn rename(
        &self,
        uri: &AssetUri,
        byte: usize,
        new_name: &str,
    ) -> Result<RenamePlan, RenameError> {
        let (_, selected) = self.site_at(uri, byte).ok_or(RenameError::Unresolved)?;
        let resolved = self.resolver(uri).resolve(selected);
        if resolved.locations.is_empty() {
            return Err(RenameError::Unresolved);
        }
        if selected.kind == Kind::Import {
            return self.rename_import(&resolved.locations[0].uri, new_name);
        }
        if !valid_name(selected.kind, new_name) {
            return Err(RenameError::InvalidName(new_name.to_owned()));
        }
        if !unique(selected.kind, &resolved.locations) {
            return Err(RenameError::Conflict);
        }
        let targets = resolved.locations;
        let mut locations: BTreeSet<_> = targets.iter().cloned().collect();
        let mut ambiguous = false;
        self.visit_uses(selected.kind, |file, span, resolved| {
            if intersects(&targets, resolved) {
                ambiguous |= resolved.iter().any(|location| !targets.contains(location));
                locations.insert(Location {
                    uri: file.clone(),
                    span,
                });
            }
        });
        if ambiguous {
            return Err(RenameError::Conflict);
        }
        let mut edits = BTreeMap::<_, Vec<_>>::new();
        for location in locations {
            let document = &self.documents[&location.uri];
            if !document.complete {
                return Err(RenameError::Incomplete(location.uri.as_str().to_owned()));
            }
            edits.entry(location.uri).or_default().push(TextEdit {
                start: location.span.start,
                end: location.span.end,
                replacement: new_name.to_owned(),
            });
        }
        if edits.iter().all(|(uri, edits)| {
            edits.iter().all(|edit| {
                self.documents[uri].source.text().get(edit.start..edit.end) == Some(new_name)
            })
        }) {
            return Ok(RenamePlan {
                edits: BTreeMap::new(),
                moved_file: None,
            });
        }
        self.validate_rename(&edits, selected.kind, new_name, &targets)?;
        Ok(RenamePlan {
            edits,
            moved_file: None,
        })
    }

    fn validate_rename(
        &self,
        edits: &BTreeMap<AssetUri, Vec<TextEdit>>,
        kind: Kind,
        new_name: &str,
        targets: &[Location],
    ) -> Result<(), RenameError> {
        let mut candidate = self.clone();
        for (uri, edits) in edits {
            let source = &self.documents[uri].source;
            candidate.insert(uri.clone(), source.apply(source.version(), edits)?);
            if !candidate.documents[uri].complete {
                return Err(RenameError::Conflict);
            }
        }
        let affected: BTreeSet<_> = targets
            .iter()
            .flat_map(|location| self.affected_by(&location.uri))
            .collect();
        let renamed: BTreeSet<_> = targets
            .iter()
            .map(|target| location_after(&target.uri, target.span, edits))
            .collect();
        for uri in affected {
            let Some(before) = self.documents.get(&uri) else {
                continue;
            };
            if !before.complete {
                return Err(RenameError::Incomplete(uri.as_str().to_owned()));
            }
            let after = &candidate.documents[&uri];
            let old_resolver = self.resolver(&uri);
            let new_resolver = candidate.resolver(&uri);
            if matches!(kind, Kind::Template | Kind::Path) {
                let mut names = BTreeMap::<_, (usize, bool)>::new();
                for (projection, site) in new_resolver.declarations(kind, 0) {
                    if site.scope().is_some()
                        || new_resolver
                            .declaring_node(projection.uri, site)
                            .is_some_and(|node| node.tag == "extern")
                    {
                        continue;
                    }
                    let (count, includes_target) = names
                        .entry(new_resolver.visible_name(kind, projection, site))
                        .or_default();
                    *count += 1;
                    *includes_target |= renamed.contains(&super::location(projection.uri, site));
                }
                if names
                    .values()
                    .any(|&(count, includes_target)| count > 1 && includes_target)
                {
                    return Err(RenameError::Conflict);
                }
            }
            let file_edits = edits.get(&uri).map(Vec::as_slice).unwrap_or_default();
            for old in &before.sites {
                if old.declared() {
                    if targets.contains(&Location {
                        uri: uri.clone(),
                        span: old.span,
                    }) && after.sites.iter().any(|site| {
                        site.declared()
                            && site.name == qualified_replacement(&old.name, new_name)
                            && compatible(kind, site.kind)
                            && site.scope() == old.scope().map(|span| mapped_span(span, file_edits))
                            && site.theme() == old.theme()
                            && !renamed.contains(&super::location(&uri, site))
                    }) {
                        return Err(RenameError::Conflict);
                    }
                    continue;
                }
                let old_targets = old_resolver.resolve(old).locations;
                let at = mapped_byte(old.span.start, file_edits);
                let index = after.sites.partition_point(|site| site.span.start < at);
                let new = after.sites[index..]
                    .iter()
                    .take_while(|site| site.span.start == at)
                    .find(|site| site.kind == old.kind);
                let Some(new) = new else {
                    if !old_targets.is_empty() {
                        return Err(RenameError::Conflict);
                    }
                    continue;
                };
                let new_targets = new_resolver.resolve(new).locations;
                let mut expected: Vec<_> = old_targets
                    .iter()
                    .map(|target| location_after(&target.uri, target.span, edits))
                    .collect();
                expected.sort();
                if new_targets != expected {
                    return Err(RenameError::Conflict);
                }
            }
        }
        Ok(())
    }

    fn import_basename(&self, file: &AssetUri, site: &Site) -> Option<ByteSpan> {
        let source = self.source(file)?.text();
        let authored = source.get(site.span.start..site.span.end)?;
        let filename = match &site.role {
            Role::Import(target) => target.rel_path().rsplit('/').next()?,
            _ => return None,
        };
        let offset = authored.rfind(filename)?;
        Some(ByteSpan {
            start: site.span.start + offset,
            end: site.span.start + offset + filename.len(),
        })
    }

    fn rename_import(&self, target: &AssetUri, name: &str) -> Result<RenamePlan, RenameError> {
        let Some(stem) = name.strip_suffix(".fret") else {
            return Err(RenameError::InvalidName(name.to_owned()));
        };
        if stem.is_empty() || !stem.chars().all(identifier_char) {
            return Err(RenameError::InvalidName(name.to_owned()));
        }
        let old_name = target
            .rel_path()
            .rsplit('/')
            .next()
            .ok_or(RenameError::Conflict)?;
        if name == old_name {
            return Ok(RenamePlan {
                edits: BTreeMap::new(),
                moved_file: None,
            });
        }
        let base = &target.as_str()[..target.as_str().len() - old_name.len()];
        let destination = self
            .roots
            .resolve(&format!("{base}{name}"))
            .map_err(|_| RenameError::InvalidName(name.to_owned()))?;
        if self.documents.contains_key(&destination) {
            return Err(RenameError::Conflict);
        }
        let mut edits = BTreeMap::<_, Vec<_>>::new();
        for (file, doc) in &self.documents {
            for site in doc
                .sites
                .iter()
                .filter(|site| matches!(&site.role, Role::Import(import) if import == target))
            {
                if !doc.complete {
                    return Err(RenameError::Incomplete(file.as_str().to_owned()));
                }
                let span = self
                    .import_basename(file, site)
                    .ok_or(RenameError::Conflict)?;
                edits.entry(file.clone()).or_default().push(TextEdit {
                    start: span.start,
                    end: span.end,
                    replacement: name.to_owned(),
                });
            }
        }
        Ok(RenamePlan {
            edits,
            moved_file: Some((target.clone(), destination)),
        })
    }
}

fn unique(kind: Kind, locations: &[Location]) -> bool {
    locations.len() == 1
        || matches!(kind, Kind::Token | Kind::Class)
            && locations
                .first()
                .is_some_and(|first| locations.iter().all(|entry| entry.uri == first.uri))
}

fn valid_name(kind: Kind, name: &str) -> bool {
    if matches!(name, "true" | "false" | "null" | "inf" | "nan") {
        return false;
    }
    let segment = |part: &str| !part.is_empty() && part.chars().all(identifier_char);
    match kind {
        Kind::Path | Kind::Parameter => name.split('.').all(|part| {
            part.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
                && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        }),
        Kind::Token => name != "env" && !name.starts_with("env.") && name.split('.').all(segment),
        Kind::Template => {
            name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_') && segment(name)
        }
        _ => segment(name),
    }
}

fn qualified_replacement(old: &str, name: &str) -> String {
    format!("{}{name}", &old[..old.len() - tail(old).len()])
}

fn location_after(
    uri: &AssetUri,
    span: ByteSpan,
    edits: &BTreeMap<AssetUri, Vec<TextEdit>>,
) -> Location {
    Location {
        uri: uri.clone(),
        span: mapped_span(span, edits.get(uri).map(Vec::as_slice).unwrap_or_default()),
    }
}

fn mapped_span(span: ByteSpan, edits: &[TextEdit]) -> ByteSpan {
    ByteSpan {
        start: mapped_byte(span.start, edits),
        end: mapped_byte(span.end, edits),
    }
}

fn mapped_byte(byte: usize, edits: &[TextEdit]) -> usize {
    edits
        .iter()
        .take_while(|edit| edit.end <= byte)
        .fold(byte, |at, edit| {
            at - (edit.end - edit.start) + edit.replacement.len()
        })
}
