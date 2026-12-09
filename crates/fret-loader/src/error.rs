use core::fmt;

/// Deterministic load/verification failures mapped 1:1 to `E6xx` / `W603` diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoadError {
    /// `E608`: Corrupt `.fretb`/`.fretpak` header, padding, directory, type table, or digest.
    InvalidHeaderOrDigest,
    /// `E609`: `HostSchemaHash` / `TargetPkgIdHash` or binary SemVer range mismatch.
    BindingOrVersionMismatch,
    /// `E610`: `ROLE_MOD` carries forbidden section, secret type, or disallowed opcode/owner.
    ModForbiddenBinarySection,
    /// `E611`: `0x0D FlatExprDag` topology, type, taint, branch, or operand invariant failure.
    InvalidExprDagTopology,
    /// `E612`: Demand-imported token slot, `SlotTypeTag`, or `DiscreteEnum` ABI mismatch.
    TokenAbiMismatch,
    /// `E613`: Static ROM/Mod policy, color/HDR, typography, motion timing, or quota-claim violation.
    ModPolicyOrBoundsViolation,
    /// `E614`: Required or verified Ed25519 bundle signature missing or invalid.
    SignatureRequiredOrInvalid,
    /// `W603`: Cumulative quota overflow, pool index limit, or nominal `TypeId` exhaustion.
    QuotaExceededFailClosed,
}

impl LoadError {
    /// Returns the normative ABI diagnostic code for this error.
    #[inline]
    pub const fn diagnostic_code(self) -> &'static str {
        match self {
            Self::InvalidHeaderOrDigest => "E608",
            Self::BindingOrVersionMismatch => "E609",
            Self::ModForbiddenBinarySection => "E610",
            Self::InvalidExprDagTopology => "E611",
            Self::TokenAbiMismatch => "E612",
            Self::ModPolicyOrBoundsViolation => "E613",
            Self::SignatureRequiredOrInvalid => "E614",
            Self::QuotaExceededFailClosed => "W603",
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let desc = match self {
            Self::InvalidHeaderOrDigest => {
                "corrupt container header, directory, padding, or digest"
            }
            Self::BindingOrVersionMismatch => "host binding hash or SemVer range mismatch",
            Self::ModForbiddenBinarySection => {
                "mod bundle uses forbidden binary section, type, or opcode"
            }
            Self::InvalidExprDagTopology => {
                "invalid flat expression DAG topology, typing, or taint flow"
            }
            Self::TokenAbiMismatch => "token schema or enum ABI mismatch",
            Self::ModPolicyOrBoundsViolation => "static ROM or mod capability bounds violation",
            Self::SignatureRequiredOrInvalid => "bundle Ed25519 signature missing or invalid",
            Self::QuotaExceededFailClosed => "pool index or admission quota exceeded (fail-closed)",
        };
        write!(f, "{}: {desc}", self.diagnostic_code())
    }
}

impl std::error::Error for LoadError {}

/// Bounds-checked little-endian binary reader with zero panics and zero `unsafe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafeBytes<'a>(pub &'a [u8]);

impl<'a> SafeBytes<'a> {
    #[inline]
    pub fn slice(&self, offset: usize, len: usize) -> Option<&'a [u8]> {
        let end = offset.checked_add(len)?;
        self.0.get(offset..end)
    }

    #[inline]
    pub fn is_all_zero(&self, start: usize, end: usize) -> bool {
        match self.0.get(start..end) {
            Some(s) => s.iter().all(|&b| b == 0),
            None => false,
        }
    }

    #[inline]
    pub fn u8_at(&self, offset: usize) -> Option<u8> {
        self.0.get(offset).copied()
    }

    #[inline]
    pub fn u16_le(&self, offset: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.slice(offset, 2)?.try_into().ok()?))
    }

    #[inline]
    pub fn u32_le(&self, offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.slice(offset, 4)?.try_into().ok()?))
    }

    #[inline]
    pub fn u64_le(&self, offset: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.slice(offset, 8)?.try_into().ok()?))
    }

    #[inline]
    pub fn f32_le(&self, offset: usize) -> Option<f32> {
        Some(f32::from_bits(self.u32_le(offset)?))
    }

    #[inline]
    pub fn bytes16(&self, offset: usize) -> Option<[u8; 16]> {
        self.slice(offset, 16)?.try_into().ok()
    }

    #[inline]
    pub fn bytes64(&self, offset: usize) -> Option<[u8; 64]> {
        self.slice(offset, 64)?.try_into().ok()
    }
}
