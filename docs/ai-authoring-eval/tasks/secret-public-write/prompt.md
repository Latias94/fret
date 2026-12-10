Write an intentionally rejected compiler regression fixture with an exported `RecoveryStatus` component. The host injects read-only `recovery.code: Secret<String>`. In a public button's `on press` handler, compare the code with the empty string and attempt to `set` public local state `has_code: Bool` from the result. Show the public state as “Code present” or “No code”.

Keep the module otherwise well-typed. The compiler must reject the write with `E501` because the comparison still returns `Secret<Bool>`.
