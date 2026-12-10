Export `MarkerBridge`, a debug panel for a host wire integration. Define four typed actions and four buttons with these lexical handles and `on press` effects.

| Handle | Host action ID | Payload |
| --- | --- | --- |
| `&pause` | `replay.pause` | Absent |
| `&clear_note` | `replay.note` | One positional `String?`, sent as explicit `null` |
| `&jump` | `replay.jump` | One positional `u64`, sent as `18_446_744_073_709_551_615u64` |
| `&sync_index` | `replay.index` | Named fields `track: String` and `markers: List<ReplayMarker>`, using `"main"` and read-only `replay.markers: List<ReplayMarker>` |

Export `ReplayMarker` with `key: String` and `tick: u64?`. The host may supply a marker whose key is the literal string `$u64`, a marker at the maximum unsigned tick, and a pending marker whose tick is null. Keep the distinction between absence and null and preserve the full unsigned ID in the action payload.
