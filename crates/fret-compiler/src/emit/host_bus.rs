//! Canonical ABI v1 host FFI descriptor tables.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;

use fret_loader::LoadError::InvalidHeaderOrDigest;
use fret_loader::{
    ActionDesc, ControlWrapDesc, DOMAIN_HOSTABI, EntryPortDesc, ExternSlotDesc,
    HOST_BUS_HEADER_LEN, HOST_BUS_RECORD_LEN, LoadError, MaterialParamLayout, SectionKind,
    verify_host_bus_bindings,
};

use super::container::Section;
use crate::blake3::{blake3_64, blake3_128_domain};

/// Host ABI input keyed by the UTF-8 names used to assign descriptor hashes and IDs.
#[derive(Debug, Default)]
pub(crate) struct HostBus {
    pub(crate) externs: BTreeMap<String, ExternSlotDesc>,
    pub(crate) actions: BTreeMap<String, ActionDesc>,
    pub(crate) action_types: BTreeMap<String, u16>,
    pub(crate) control_wraps: BTreeMap<String, BTreeMap<(String, u64), ControlWrapDesc>>,
    pub(crate) materials: BTreeMap<String, MaterialParamLayout>,
    pub(crate) entry_ports: BTreeMap<(String, String), EntryPortDesc>,
}

/// Encodes and verifies the five tables and hashes the section, including table counts.
pub(crate) fn encode(bus: &HostBus) -> Result<(Section, [u8; 16]), LoadError> {
    if bus.entry_ports.len() > usize::from(u16::MAX) + 1 {
        return Err(InvalidHeaderOrDigest);
    }
    let table_lengths = [
        bus.externs.len(),
        bus.actions.len(),
        bus.control_wraps.values().map(BTreeMap::len).sum(),
        bus.materials.len(),
        bus.entry_ports.len(),
    ];
    let record_count = table_lengths.into_iter().try_fold(0usize, |sum, len| {
        sum.checked_add(len).ok_or(InvalidHeaderOrDigest)
    })?;
    let count = u32::try_from(record_count).map_err(|_| InvalidHeaderOrDigest)?;
    let byte_len = record_count
        .checked_mul(HOST_BUS_RECORD_LEN)
        .and_then(|len| len.checked_add(HOST_BUS_HEADER_LEN))
        .filter(|&len| u32::try_from(len).is_ok())
        .ok_or(InvalidHeaderOrDigest)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(byte_len)
        .map_err(|_| LoadError::QuotaExceededFailClosed)?;
    for len in table_lengths {
        let count = u32::try_from(len).map_err(|_| InvalidHeaderOrDigest)?;
        bytes.extend_from_slice(&count.to_le_bytes());
    }
    bytes.extend_from_slice(&[0; 12]);

    for (index, (name, slot)) in bus.externs.iter().enumerate() {
        let id = u32::try_from(index).map_err(|_| InvalidHeaderOrDigest)?;
        bytes.extend_from_slice(&blake3_64(name.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&slot.type_layout_hash.to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&slot.byte_size.to_le_bytes());
        bytes.extend_from_slice(&slot.byte_align.to_le_bytes());
        bytes.extend_from_slice(&slot.flags.to_le_bytes());
        bytes.extend_from_slice(&slot.secret_mask_table_offset.to_le_bytes());
    }
    for (index, (name, action)) in bus.actions.iter().enumerate() {
        let id = u32::try_from(index).map_err(|_| InvalidHeaderOrDigest)?;
        bytes.extend_from_slice(&blake3_64(name.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&action.payload_layout_hash.to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&action.payload_byte_size.to_le_bytes());
        bytes.extend_from_slice(&action.flags.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
    }
    let mut control_id = 0u32;
    for (tag, wraps) in &bus.control_wraps {
        // Keep the controller name addressable, favoring the more capable contract
        // when multiple components share a controller name.
        let Some((primary, wrap)) = wraps.iter().max_by_key(|(_, wrap)| wrap.flags) else {
            continue;
        };
        let others =
            wraps
                .iter()
                .filter(|(key, _)| *key != primary)
                .map(|((component, protocol), wrap)| {
                    (
                        blake3_64(format!("{tag}/{component}/{protocol:016x}").as_bytes()),
                        wrap,
                    )
                });
        for (key, wrap) in std::iter::once((blake3_64(tag.as_bytes()), wrap)).chain(others) {
            bytes.extend_from_slice(&key.to_le_bytes());
            bytes.extend_from_slice(&wrap.protocol_hash.to_le_bytes());
            bytes.extend_from_slice(&control_id.to_le_bytes());
            bytes.extend_from_slice(&wrap.flags.to_le_bytes());
            bytes.extend_from_slice(&[0; 8]);
            control_id = control_id.checked_add(1).ok_or(InvalidHeaderOrDigest)?;
        }
    }
    for (name, material) in &bus.materials {
        bytes.extend_from_slice(&blake3_64(name.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&material.param_schema_hash.to_le_bytes());
        bytes.extend_from_slice(&material.byte_size.to_le_bytes());
        bytes.extend_from_slice(&material.flags.to_le_bytes());
        bytes.extend_from_slice(&[0; 8]);
    }
    for (index, ((component, name), port)) in bus.entry_ports.iter().enumerate() {
        let id = u16::try_from(index).map_err(|_| InvalidHeaderOrDigest)?;
        bytes.extend_from_slice(&blake3_64(component.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&blake3_64(name.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&port.type_layout_hash.to_le_bytes());
        bytes.extend_from_slice(&[port.port_kind as u8, port.flags]);
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
    }

    verify_host_bus_bindings(&bytes)?;
    let hash = blake3_128_domain(DOMAIN_HOSTABI, &[], &bytes);
    Ok((
        Section {
            kind: SectionKind::HostBusBindings,
            count,
            bytes,
        },
        hash,
    ))
}

#[cfg(test)]
mod tests {
    use fret_loader::EntryPortKind;

    use super::*;

    #[test]
    fn entry_ports_use_component_then_port_name_order_for_dense_ids() -> Result<(), LoadError> {
        let port = EntryPortDesc {
            comp_name_hash: 0,
            port_name_hash: 0,
            type_layout_hash: 47,
            port_kind: EntryPortKind::Out,
            flags: 0,
            port_id: 99,
        };
        let mut bus = HostBus::default();
        bus.entry_ports.extend([
            (("Z".into(), "a".into()), port),
            (("A".into(), "é".into()), port),
            (("A".into(), "z".into()), port),
        ]);
        let (section, hash) = encode(&bus)?;
        assert_eq!(section.count, 3);
        assert_eq!(hash, blake3_128_domain(DOMAIN_HOSTABI, &[], &section.bytes));
        let parsed = verify_host_bus_bindings(&section.bytes)?;
        for (id, (component, name)) in [("A", "z"), ("A", "é"), ("Z", "a")].into_iter().enumerate()
        {
            assert_eq!(
                parsed.entry_port(id),
                Some(EntryPortDesc {
                    comp_name_hash: blake3_64(component.as_bytes()),
                    port_name_hash: blake3_64(name.as_bytes()),
                    port_id: u16::try_from(id).map_err(|_| InvalidHeaderOrDigest)?,
                    ..port
                })
            );
        }
        Ok(())
    }
}
