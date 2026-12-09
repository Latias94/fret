use crate::error::{LoadError, SafeBytes};

pub const HOST_BUS_HEADER_LEN: usize = 32;
pub const HOST_BUS_RECORD_LEN: usize = 32;
pub const MAX_MATERIAL_PARAM_BYTES: u32 = 64;

pub const EXTERN_FLAG_READONLY: u16 = 1 << 0;
pub const EXTERN_FLAG_IS_OUTER_SECRET: u16 = 1 << 1;
pub const EXTERN_FLAG_CONTAINS_SECRET: u16 = 1 << 2;

pub const ACTION_FLAG_HAS_SECRET_FIELD: u32 = 1 << 0;
pub const CONTROL_WRAP_FLAG_ACCEPTS_SECRET: u32 = 1 << 0;

pub const ENTRY_PORT_FLAG_REQUIRED: u8 = 1 << 0;
pub const ENTRY_PORT_FLAG_INOUT: u8 = 1 << 1;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryPortKind {
    CompParam = 0,
    Event = 1,
    Out = 2,
}

impl EntryPortKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::CompParam),
            1 => Some(Self::Event),
            2 => Some(Self::Out),
            _ => None,
        }
    }
}

/// `0x0A HostBusBindings` 32 B section header (`§3.5`, App only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostBusHeader {
    pub extern_count: u32,
    pub action_count: u32,
    pub control_wrap_count: u32,
    pub material_count: u32,
    pub entry_port_count: u32,
}

/// Table 1 (`32 B`): Host `extern` slot descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternSlotDesc {
    pub key_hash: u64,
    pub type_layout_hash: u64,
    pub slot_id: u32,
    pub byte_size: u32,
    pub byte_align: u16,
    pub flags: u16,
    pub secret_mask_table_offset: u32,
}

/// Table 2 (`32 B`): Host `action` dispatch descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionDesc {
    pub key_hash: u64,
    pub payload_layout_hash: u64,
    pub action_id: u32,
    pub payload_byte_size: u32,
    pub flags: u32,
}

/// Table 3 (`32 B`): Headless controller wrapper descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlWrapDesc {
    pub controller_tag_hash: u64,
    pub protocol_hash: u64,
    pub tag_id: u32,
    pub flags: u32,
}

/// Table 4 (`32 B`): Custom material UBO layout descriptor (`<= 64 B`, 16 B aligned).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialParamLayout {
    pub material_name_hash: u64,
    pub param_schema_hash: u64,
    pub byte_size: u32,
    pub flags: u32,
}

/// Table 5 (`32 B`): Root entry component parameter/event/out port descriptor (`§3.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPortDesc {
    pub comp_name_hash: u64,
    pub port_name_hash: u64,
    pub type_layout_hash: u64,
    pub port_kind: EntryPortKind,
    pub flags: u8,
    pub port_id: u16,
}

/// Zero-copy verified view over the 5 descriptor tables in `0x0A HostBusBindings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedHostBusBindings<'a> {
    pub header: HostBusHeader,
    extern_bytes: &'a [u8],
    action_bytes: &'a [u8],
    control_wrap_bytes: &'a [u8],
    material_bytes: &'a [u8],
    entry_port_bytes: &'a [u8],
}

impl<'a> VerifiedHostBusBindings<'a> {
    pub fn extern_slot(&self, idx: usize) -> Option<ExternSlotDesc> {
        let off = idx.checked_mul(HOST_BUS_RECORD_LEN)?;
        let r = SafeBytes(self.extern_bytes);
        if off + HOST_BUS_RECORD_LEN > self.extern_bytes.len() {
            return None;
        }
        Some(ExternSlotDesc {
            key_hash: r.u64_le(off)?,
            type_layout_hash: r.u64_le(off + 8)?,
            slot_id: r.u32_le(off + 16)?,
            byte_size: r.u32_le(off + 20)?,
            byte_align: r.u16_le(off + 24)?,
            flags: r.u16_le(off + 26)?,
            secret_mask_table_offset: r.u32_le(off + 28)?,
        })
    }

    pub fn action(&self, idx: usize) -> Option<ActionDesc> {
        let off = idx.checked_mul(HOST_BUS_RECORD_LEN)?;
        let r = SafeBytes(self.action_bytes);
        if off + HOST_BUS_RECORD_LEN > self.action_bytes.len() {
            return None;
        }
        Some(ActionDesc {
            key_hash: r.u64_le(off)?,
            payload_layout_hash: r.u64_le(off + 8)?,
            action_id: r.u32_le(off + 16)?,
            payload_byte_size: r.u32_le(off + 20)?,
            flags: r.u32_le(off + 24)?,
        })
    }

    pub fn control_wrap(&self, idx: usize) -> Option<ControlWrapDesc> {
        let off = idx.checked_mul(HOST_BUS_RECORD_LEN)?;
        let r = SafeBytes(self.control_wrap_bytes);
        if off + HOST_BUS_RECORD_LEN > self.control_wrap_bytes.len() {
            return None;
        }
        Some(ControlWrapDesc {
            controller_tag_hash: r.u64_le(off)?,
            protocol_hash: r.u64_le(off + 8)?,
            tag_id: r.u32_le(off + 16)?,
            flags: r.u32_le(off + 20)?,
        })
    }

    pub fn material(&self, idx: usize) -> Option<MaterialParamLayout> {
        let off = idx.checked_mul(HOST_BUS_RECORD_LEN)?;
        let r = SafeBytes(self.material_bytes);
        if off + HOST_BUS_RECORD_LEN > self.material_bytes.len() {
            return None;
        }
        Some(MaterialParamLayout {
            material_name_hash: r.u64_le(off)?,
            param_schema_hash: r.u64_le(off + 8)?,
            byte_size: r.u32_le(off + 16)?,
            flags: r.u32_le(off + 20)?,
        })
    }

    pub fn entry_port(&self, idx: usize) -> Option<EntryPortDesc> {
        let off = idx.checked_mul(HOST_BUS_RECORD_LEN)?;
        let r = SafeBytes(self.entry_port_bytes);
        if off + HOST_BUS_RECORD_LEN > self.entry_port_bytes.len() {
            return None;
        }
        Some(EntryPortDesc {
            comp_name_hash: r.u64_le(off)?,
            port_name_hash: r.u64_le(off + 8)?,
            type_layout_hash: r.u64_le(off + 16)?,
            port_kind: EntryPortKind::from_u8(r.u8_at(off + 24)?)?,
            flags: r.u8_at(off + 25)?,
            port_id: r.u16_le(off + 26)?,
        })
    }
}

/// Validates the `0x0A HostBusBindings` section (`32 B` header + 5 `32 B`-record tables, zero unused bytes).
pub fn verify_host_bus_bindings(sec: &[u8]) -> Result<VerifiedHostBusBindings<'_>, LoadError> {
    if sec.len() < HOST_BUS_HEADER_LEN {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let r = SafeBytes(sec);
    let extern_count = r.u32_le(0).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let action_count = r.u32_le(4).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let control_wrap_count = r.u32_le(8).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let material_count = r.u32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let entry_port_count = r.u32_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if r.u32_le(20) != Some(0) || r.u32_le(24) != Some(0) || r.u32_le(28) != Some(0) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let table_len = |count: u32| -> Result<usize, LoadError> {
        (count as usize)
            .checked_mul(HOST_BUS_RECORD_LEN)
            .ok_or(LoadError::InvalidHeaderOrDigest)
    };
    let extern_len = table_len(extern_count)?;
    let action_len = table_len(action_count)?;
    let control_wrap_len = table_len(control_wrap_count)?;
    let material_len = table_len(material_count)?;
    let entry_port_len = table_len(entry_port_count)?;

    let mut off = HOST_BUS_HEADER_LEN;
    let extern_bytes = r
        .slice(off, extern_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    off = off
        .checked_add(extern_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let action_bytes = r
        .slice(off, action_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    off = off
        .checked_add(action_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let control_wrap_bytes = r
        .slice(off, control_wrap_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    off = off
        .checked_add(control_wrap_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let material_bytes = r
        .slice(off, material_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    off = off
        .checked_add(material_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let entry_port_bytes = r
        .slice(off, entry_port_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    off = off
        .checked_add(entry_port_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if off != sec.len() {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    // 1) ExternSlotDesc
    let er = SafeBytes(extern_bytes);
    for i in 0..(extern_count as usize) {
        let base = i * HOST_BUS_RECORD_LEN;
        let byte_align = er
            .u16_le(base + 24)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let flags = er
            .u16_le(base + 26)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let valid_flags =
            EXTERN_FLAG_READONLY | EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_CONTAINS_SECRET;
        if !byte_align.is_power_of_two()
            || (flags & !valid_flags) != 0
            || ((flags & EXTERN_FLAG_IS_OUTER_SECRET) != 0
                && (flags & EXTERN_FLAG_CONTAINS_SECRET) != 0)
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    // 2) ActionDesc
    let ar = SafeBytes(action_bytes);
    for i in 0..(action_count as usize) {
        let base = i * HOST_BUS_RECORD_LEN;
        let flags = ar
            .u32_le(base + 24)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let reserved = ar
            .u32_le(base + 28)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        if (flags & !ACTION_FLAG_HAS_SECRET_FIELD) != 0 || reserved != 0 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    // 3) ControlWrapDesc
    let cr = SafeBytes(control_wrap_bytes);
    for i in 0..(control_wrap_count as usize) {
        let base = i * HOST_BUS_RECORD_LEN;
        let flags = cr
            .u32_le(base + 20)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        if (flags & !CONTROL_WRAP_FLAG_ACCEPTS_SECRET) != 0
            || cr.u32_le(base + 24) != Some(0)
            || cr.u32_le(base + 28) != Some(0)
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    // 4) MaterialParamLayout
    let mr = SafeBytes(material_bytes);
    for i in 0..(material_count as usize) {
        let base = i * HOST_BUS_RECORD_LEN;
        let byte_size = mr
            .u32_le(base + 16)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let flags = mr
            .u32_le(base + 20)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        if byte_size > MAX_MATERIAL_PARAM_BYTES
            || !byte_size.is_multiple_of(16)
            || flags != 0
            || mr.u32_le(base + 24) != Some(0)
            || mr.u32_le(base + 28) != Some(0)
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    // 5) EntryPortDesc
    let pr = SafeBytes(entry_port_bytes);
    for i in 0..(entry_port_count as usize) {
        let base = i * HOST_BUS_RECORD_LEN;
        let port_kind = pr
            .u8_at(base + 24)
            .and_then(EntryPortKind::from_u8)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let flags = pr
            .u8_at(base + 25)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let reserved = pr
            .u32_le(base + 28)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        if (flags & !(ENTRY_PORT_FLAG_REQUIRED | ENTRY_PORT_FLAG_INOUT)) != 0
            || (port_kind != EntryPortKind::CompParam && (flags & ENTRY_PORT_FLAG_INOUT) != 0)
            || reserved != 0
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    Ok(VerifiedHostBusBindings {
        header: HostBusHeader {
            extern_count,
            action_count,
            control_wrap_count,
            material_count,
            entry_port_count,
        },
        extern_bytes,
        action_bytes,
        control_wrap_bytes,
        material_bytes,
        entry_port_bytes,
    })
}
