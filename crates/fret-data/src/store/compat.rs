use super::*;
use crate::patch::{AdmittedRead, MountSchemaAdmission};

#[derive(Debug)]
pub(super) struct MountSchema {
    admission: Arc<MountSchemaAdmission>,
    faults: FxHashMap<SmolStr, PathId>,
}

impl DataStore {
    pub(crate) fn install_mount_schema(
        &mut self,
        token: MountToken,
        admission: &Arc<MountSchemaAdmission>,
    ) {
        self.mounts
            .get_mut(&token)
            .expect("registered mount")
            .schema = Some(Box::new(MountSchema {
            admission: Arc::clone(admission),
            faults: FxHashMap::default(),
        }));
    }

    fn preparing_schema(&self) -> Option<&MountSchema> {
        self.mounts
            .get(&self.journal.as_ref()?.mount)?
            .schema
            .as_deref()
    }

    pub(crate) fn admitted_extern(&mut self, name: &str) -> Option<Expr> {
        let schema = self.preparing_schema()?;
        Some(match schema.admission.reads.get(name)? {
            AdmittedRead::Pinned(value) | AdmittedRead::Default(value) => {
                Expr::literal(value.clone())
            }
            AdmittedRead::Fault(fault, kind) => {
                let path = if let Some(&id) = schema.faults.get(name) {
                    id
                } else {
                    self.add_compat_fault(name, *fault, *kind)
                };
                Expr::Direct(path)
            }
        })
    }

    fn add_compat_fault(&mut self, name: &str, fault: EvalFault, kind: ValueKind) -> PathId {
        let value = match kind {
            ValueKind::I64 => I64(0),
            ValueKind::F64 => UiValue::F64(0.0),
            ValueKind::Bool => Bool(false),
            ValueKind::Color => UiValue::Color(fret_render::Color::TRANSPARENT),
            _ => unreachable!("validated compatibility slot kind"),
        };
        let owner = self
            .journal
            .as_ref()
            .expect("mount admission transaction")
            .mount;
        let (path, index) = self.state.interner.insert_anonymous();
        self.init_path_slot(
            path,
            index,
            PathState {
                origin: Token,
                local_kind: Some(LocalKind {
                    kind,
                    nullable: false,
                }),
                initialized: true,
                fault: Some(fault),
                ..PathState::default()
            },
            value,
        );
        self.mounts
            .get_mut(&owner)
            .and_then(|mount| mount.schema.as_mut())
            .expect("registered mount schema")
            .faults
            .insert(name.into(), path);
        path
    }

    pub(super) fn rollback_mount_schema(&mut self, journal: &Journal) {
        if let Some(schema) = self
            .mounts
            .get_mut(&journal.mount)
            .and_then(|mount| mount.schema.as_mut())
        {
            schema
                .faults
                .retain(|_, path| !journal.added.contains(path));
        }
    }

    pub(crate) fn substitutes_missing_extern(&self, name: &str) -> bool {
        self.preparing_schema()
            .and_then(|schema| schema.admission.reads.get(name))
            .is_some_and(|value| !matches!(value, AdmittedRead::Pinned(_)))
    }
}
