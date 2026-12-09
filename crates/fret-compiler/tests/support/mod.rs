use fret_compiler::{
    CompileOptions, CompileOutput, PackageFs, Severity, WorkspaceManifest, blake3_128_domain,
    compile_package,
};
use fret_loader::{
    BundleRole, DOMAIN_HOSTABI, FretbHeader, MAX_SECTIONS, MountProfile, SectionEntry, SectionKind,
    VerifiedHostBusBindings, verify_fretb_envelope, verify_host_bus_bindings,
};

#[track_caller]
pub fn compile(
    fs: &dyn PackageFs,
    root: &str,
    workspace: Option<&WorkspaceManifest>,
) -> CompileOutput {
    let output = compile_package(fs, root, workspace, &CompileOptions::default());
    assert!(
        output
            .diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "{root} failed to compile: {:#?}",
        output.diagnostics
    );
    assert!(output.fretb.is_some(), "{root} did not emit a .fretb");
    output
}

#[derive(Debug)]
pub struct Bundle<'a> {
    bytes: &'a [u8],
    pub header: FretbHeader,
    sections: [Option<SectionEntry>; MAX_SECTIONS],
}

impl<'a> Bundle<'a> {
    #[track_caller]
    pub fn verify(bytes: &'a [u8], role: BundleRole, binding: Option<[u8; 16]>) -> Self {
        let (header, sections) = verify_fretb_envelope(
            bytes,
            binding,
            &MountProfile::default(),
            blake3_128_domain,
            |_, _| false,
        )
        .unwrap_or_else(|error| panic!("{role:?} .fretb envelope: {error}"));
        assert_eq!(header.role, role);
        Self {
            bytes,
            header,
            sections,
        }
    }

    pub fn section(&self, kind: SectionKind) -> Option<&'a [u8]> {
        self.sections
            .iter()
            .flatten()
            .find(|section| section.kind == kind)
            .and_then(|section| section.slice(self.bytes))
    }

    #[track_caller]
    pub fn require_section(&self, kind: SectionKind) -> &'a [u8] {
        self.section(kind)
            .unwrap_or_else(|| panic!("missing {kind:?} section"))
    }

    #[track_caller]
    pub fn host_bus(&self) -> VerifiedHostBusBindings<'a> {
        let section = self.require_section(SectionKind::HostBusBindings);
        assert_eq!(
            self.header.binding_hash,
            blake3_128_domain(DOMAIN_HOSTABI, &[], section)
        );
        verify_host_bus_bindings(section).expect("invalid HostBusBindings section")
    }
}
