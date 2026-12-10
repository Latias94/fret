//! C99 data types. Values crossing the ABI are integers and C-layout structs.

use std::{ffi::c_void, mem, slice};

pub type FretStatus = u32;
pub type FretResult<T> = Result<T, FretStatus>;

pub const FRET_OK: FretStatus = 0;
pub const FRET_ERR_INVALID_ARGUMENT: FretStatus = 1;
pub const FRET_ERR_STALE_HANDLE: FretStatus = 2;
pub const FRET_ERR_CAPACITY: FretStatus = 3;
pub const FRET_ERR_OUT_OF_MEMORY: FretStatus = 4;
pub const FRET_ERR_ASSET: FretStatus = 5;
pub const FRET_ERR_UNSUPPORTED: FretStatus = 6;
pub const FRET_ERR_BUSY: FretStatus = 7;
pub const FRET_ERR_REJECTED: FretStatus = 8;
pub const FRET_ERR_PANIC: FretStatus = 9;
pub const FRET_ERR_NOT_FOUND: FretStatus = 10;

pub const FRET_ABI_VERSION: u32 = 1;
pub const FRET_CHAIN_SESSION_LIMITS: u32 = 1;
pub const FRET_DIRECTION_LTR: u32 = 0;
pub const FRET_DIRECTION_RTL: u32 = 1;
pub const FRET_CANCEL_CONTROLLER_DISCONNECTED: u32 = 1;
pub const FRET_CANCEL_OS_OVERLAY: u32 = 2;
pub const FRET_CANCEL_HOST: u32 = 3;
pub const FRET_POINTER_MOVE: u32 = 0;
pub const FRET_POINTER_DOWN: u32 = 1;
pub const FRET_POINTER_UP: u32 = 2;
pub const FRET_POINTER_CANCEL: u32 = 3;
pub const FRET_POINTER_LEAVE: u32 = 4;
pub const FRET_NAV_UP: u32 = 1;
pub const FRET_NAV_DOWN: u32 = 2;
pub const FRET_NAV_LEFT: u32 = 3;
pub const FRET_NAV_RIGHT: u32 = 4;
pub const FRET_NAV_CONFIRM: u32 = 5;
pub const FRET_NAV_CANCEL: u32 = 6;

macro_rules! handle {
    ($name:ident, $storage:ty) => {
        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct $name {
            pub id: $storage,
        }
    };
}

handle!(FretContextHandle, u64);
handle!(FretSessionHandle, u64);
handle!(FretNodeHandle, u64);
handle!(FretSymbolId, u32);

/// Host-owned zeroed storage. It must remain at a stable address once first used.
#[repr(C)]
#[derive(Default)]
pub struct FretContextPool {
    storage: [usize; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretBytes {
    pub data: *const u8,
    pub len: usize,
}

impl FretBytes {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            data: if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr()
            },
            len: bytes.len(),
        }
    }

    /// # Safety
    /// Any nonempty range must be readable throughout the returned borrow.
    pub unsafe fn read<'a>(self) -> FretResult<&'a [u8]> {
        // SAFETY: The caller provides the lifetime and readable allocation.
        unsafe { read_slice(self.data, self.len) }
    }

    pub(crate) unsafe fn utf8<'a>(self) -> FretResult<&'a str> {
        // SAFETY: The enclosing ABI call owns the borrow duration.
        std::str::from_utf8(unsafe { self.read()? }).map_err(|_| FRET_ERR_INVALID_ARGUMENT)
    }
}

pub(crate) fn checked_ptr<T>(ptr: *const T) -> FretResult<()> {
    if ptr.is_null() || !ptr.is_aligned() {
        return Err(FRET_ERR_INVALID_ARGUMENT);
    }
    Ok(())
}

pub(crate) unsafe fn read_slice<'a, T>(ptr: *const T, count: usize) -> FretResult<&'a [T]> {
    if count == 0 {
        return Ok(&[]);
    }
    checked_ptr(ptr)?;
    count
        .checked_mul(mem::size_of::<T>())
        .filter(|&size| size <= isize::MAX as usize)
        .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
    // SAFETY: The caller guarantees initialization, lifetime and a single readable allocation.
    Ok(unsafe { slice::from_raw_parts(ptr, count) })
}

pub(crate) unsafe fn descriptor<T: Copy + Default>(ptr: *const T) -> FretResult<T> {
    if ptr.is_null() {
        return Ok(T::default());
    }
    checked_ptr(ptr)?;
    // SAFETY: The caller guarantees a readable descriptor of the advertised type.
    Ok(unsafe { ptr.read() })
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretChainedStruct {
    pub s_type: u32,
    pub next_in_chain: *const FretChainedStruct,
}

pub type FretAllocFn = unsafe extern "C" fn(*mut c_void, usize, usize) -> *mut c_void;
pub type FretReallocFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, usize, usize, usize) -> *mut c_void;
pub type FretFreeFn = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, usize);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretAllocator {
    pub alloc_fn: Option<FretAllocFn>,
    pub realloc_fn: Option<FretReallocFn>,
    pub free_fn: Option<FretFreeFn>,
    pub user_data: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretContextDesc {
    pub next_in_chain: *const FretChainedStruct,
    pub allocator: FretAllocator,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretSessionDesc {
    pub next_in_chain: *const FretChainedStruct,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub action_capacity: u32,
    pub action_str_capacity: u32,
    pub direction: u32,
    pub rows: FretVirtualSource,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretSessionLimits {
    pub chain: FretChainedStruct,
    pub max_asset_bytes: u32,
    pub max_virtual_rows: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretFrameDesc {
    pub next_in_chain: *const FretChainedStruct,
    pub monotonic_ns: u64,
    pub delta_seconds: f32,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

/// Borrowed array of UTF-8 host binding names.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretNameList {
    pub names: *const FretBytes,
    pub count: usize,
}

impl FretNameList {
    pub(crate) unsafe fn read<'a>(self, budget: &mut usize) -> FretResult<Vec<&'a str>> {
        let descriptors = self
            .count
            .checked_mul(mem::size_of::<FretBytes>())
            .ok_or(FRET_ERR_CAPACITY)?;
        *budget = budget.checked_sub(descriptors).ok_or(FRET_ERR_CAPACITY)?;
        // SAFETY: The caller provides the descriptor array and borrows its names for the load.
        unsafe { read_slice(self.names, self.count)? }
            .iter()
            .map(|name| {
                *budget = budget.checked_sub(name.len).ok_or(FRET_ERR_CAPACITY)?;
                // SAFETY: The name span stays readable for the load call.
                let name = unsafe { name.utf8()? };
                if name.is_empty() {
                    return Err(FRET_ERR_INVALID_ARGUMENT);
                }
                Ok(name)
            })
            .collect()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretAssetDesc {
    pub next_in_chain: *const FretChainedStruct,
    pub bytes: FretBytes,
    pub entry_name: FretBytes,
    pub host_schema_hash: [u8; 16],
    pub externs: FretNameList,
    pub actions: FretNameList,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretVirtualRow {
    pub key: u64,
    pub label: FretBytes,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretVirtualRows {
    pub rows: *const FretVirtualRow,
    pub count: u32,
    pub reserved: u32,
}

pub type FretPullRowsFn =
    unsafe extern "C" fn(*mut c_void, u64, u32, *mut FretVirtualRows) -> FretStatus;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretVirtualSource {
    pub pull_fn: Option<FretPullRowsFn>,
    pub user_data: *mut c_void,
    pub count: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretA11yAlert {
    pub kind: u32,
    pub reserved: u32,
    pub text: FretBytes,
}

pub const FRET_A11Y_FOCUS: u32 = 1;
pub const FRET_A11Y_POLITE: u32 = 2;
pub const FRET_A11Y_ASSERTIVE: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretA11yAlerts {
    pub alerts: *const FretA11yAlert,
    pub count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_binding_name_lists_share_a_byte_limit() {
        let names = [FretBytes::of(b"host.name")];
        let list = FretNameList {
            names: names.as_ptr(),
            count: names.len(),
        };
        let charge = mem::size_of::<FretBytes>() + names[0].len;
        for (limit, expected) in [
            (2 * charge - 1, Err(FRET_ERR_CAPACITY)),
            (2 * charge, Ok(vec!["host.name"])),
        ] {
            let mut budget = limit;
            // SAFETY: The test keeps the list and its static name live for both reads.
            unsafe {
                assert_eq!(list.read(&mut budget), Ok(vec!["host.name"]));
                assert_eq!(list.read(&mut budget), expected);
            }
        }
    }
}
