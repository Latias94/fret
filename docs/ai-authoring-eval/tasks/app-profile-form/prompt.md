Export a `ProfileForm` component with a labeled text input and weekly digest switch. Define local wrappers for `headless::TextInput` and `headless::Switch`. Connect their required writable ports with `<=>` to `profile.draft_name: String` and `profile.draft_digest: Bool`.

The host supplies read-only `profile.trimmed_name: String` as the normalized draft. Disable Save while it is empty. On Save, emit `profile.save` with named fields `display_name: String` from the normalized draft and `weekly_digest: Bool` from the switch. The host owns persistence.
