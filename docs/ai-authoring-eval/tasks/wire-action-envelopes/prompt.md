Build `MarkerBridge`, a debug panel for a host wire integration. Define four typed actions and four `button` click handlers with these exact node keys and effects.

| Button key | Host action ID | Payload |
| --- | --- | --- |
| `pause` | `replay.pause` | Absent |
| `clear-note` | `replay.note` | One positional nullable `String`, sent as explicit null |
| `jump` | `replay.jump` | One positional `u64`, sent as `18446744073709551615` |
| `sync-index` | `replay.index` | Named fields `track: String` and `markers: Map<u64?>`, using `"main"` and read-only `replay.markers: Map<u64?>` |

The host uses schema-guided action envelopes. Keep the distinction between absence and null and preserve the full unsigned ID through the wire boundary.
