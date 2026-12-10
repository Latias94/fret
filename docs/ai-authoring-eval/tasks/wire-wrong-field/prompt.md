Write an intentionally rejected compiler regression fixture with an exported `RenameAsset` component. The typed `assets.rename` action declares named fields `asset: RowKey` and `title: String`. In the button's `on press` handler, emit the action with `asset: 7u64` and the obsolete field `label: "Intro"`.

The compiler must report only `E205` for the unknown payload field.
