use std::collections::BTreeMap;

use fret_data::runtime::FretBundle;

use crate::{EntryPort, EntryPortKind, Error};

const EXTERN_READONLY: u16 = 1 << 0;
const EXTERN_SECRET: u16 = (1 << 1) | (1 << 2);
const ACTION_HAS_SECRET_FIELD: u32 = 1 << 0;
const ENTRY_PORT_REQUIRED: u8 = 1 << 0;
const ENTRY_PORT_INOUT: u8 = 1 << 1;

pub(super) struct HostBus {
    pub externs: Vec<ExternLayout>,
    pub public_action_count: usize,
    pub entry_ports: Vec<EntryPort>,
    pub signatures: BTreeMap<String, String>,
}

pub(super) struct ExternLayout {
    pub size: u32,
    pub align: u16,
    pub readonly: bool,
}

impl HostBus {
    pub fn read(bundle: &FretBundle) -> Result<Self, Error> {
        let bus = bundle.host_bus().ok_or(Error::MissingAppBundle)?;
        let mut result = Self {
            externs: Vec::new(),
            public_action_count: 0,
            entry_ports: Vec::new(),
            signatures: BTreeMap::new(),
        };
        for index in 0..bus.header.extern_count as usize {
            let desc = bus
                .extern_slot(index)
                .ok_or(Error::InvalidHostMetadata("extern"))?;
            if desc.flags & EXTERN_SECRET == 0 {
                result.externs.push(ExternLayout {
                    size: desc.byte_size,
                    align: desc.byte_align,
                    readonly: desc.flags & EXTERN_READONLY != 0,
                });
            }
            result.signatures.insert(
                format!("extern:{:016x}", desc.key_hash),
                format!(
                    "{:016x}:{}:{}:{:04x}",
                    desc.type_layout_hash, desc.byte_size, desc.byte_align, desc.flags
                ),
            );
        }
        for index in 0..bus.header.action_count as usize {
            let desc = bus
                .action(index)
                .ok_or(Error::InvalidHostMetadata("action"))?;
            result.public_action_count += usize::from(action_is_public(desc.flags));
            result.signatures.insert(
                format!("host-action:{:016x}", desc.key_hash),
                format!(
                    "{:016x}:{}:{:08x}",
                    desc.payload_layout_hash, desc.payload_byte_size, desc.flags
                ),
            );
        }
        for index in 0..bus.header.control_wrap_count as usize {
            let desc = bus
                .control_wrap(index)
                .ok_or(Error::InvalidHostMetadata("wraps"))?;
            result.signatures.insert(
                format!("wraps:{:016x}", desc.controller_tag_hash),
                format!("{:016x}:{:08x}", desc.protocol_hash, desc.flags),
            );
        }
        for index in 0..bus.header.material_count as usize {
            let desc = bus
                .material(index)
                .ok_or(Error::InvalidHostMetadata("material"))?;
            result.signatures.insert(
                format!("material:{:016x}", desc.material_name_hash),
                format!(
                    "{:016x}:{}:{:08x}",
                    desc.param_schema_hash, desc.byte_size, desc.flags
                ),
            );
        }
        for index in 0..bus.header.entry_port_count as usize {
            let desc = bus
                .entry_port(index)
                .ok_or(Error::InvalidHostMetadata("entry port"))?;
            let kind = match desc.port_kind as u8 {
                0 => EntryPortKind::Parameter,
                1 => EntryPortKind::Event,
                2 => EntryPortKind::Output,
                _ => return Err(Error::InvalidHostMetadata("entry port")),
            };
            result.entry_ports.push(EntryPort {
                entry_hash: desc.comp_name_hash,
                name_hash: desc.port_name_hash,
                type_layout_hash: desc.type_layout_hash,
                kind,
                required: desc.flags & ENTRY_PORT_REQUIRED != 0,
                inout: desc.flags & ENTRY_PORT_INOUT != 0,
                id: desc.port_id,
            });
            result.signatures.insert(
                format!(
                    "entry-port:{:016x}:{:016x}",
                    desc.comp_name_hash, desc.port_name_hash
                ),
                format!(
                    "{kind:?}:{:016x}:{:02x}:{}",
                    desc.type_layout_hash, desc.flags, desc.port_id
                ),
            );
        }
        Ok(result)
    }
}

pub(super) fn action_is_public(flags: u32) -> bool {
    flags & ACTION_HAS_SECRET_FIELD == 0
}

impl EntryPort {
    pub(super) fn flags(self) -> u8 {
        (u8::from(self.required) * ENTRY_PORT_REQUIRED) | (u8::from(self.inout) * ENTRY_PORT_INOUT)
    }
}
