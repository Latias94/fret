Write an intentionally rejected compiler regression fixture with an exported `LegacyNoteEditor` component. Declare `replay.note` with one positional `String?` argument. In the Clear note button's `on press` handler, emit the action with zero arguments.

The compiler must report only `E205` for the missing positional payload. The declared nullable type requires an explicit argument even when its value is `null`.
