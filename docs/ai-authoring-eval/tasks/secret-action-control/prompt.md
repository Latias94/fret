Write an intentionally rejected compiler regression fixture with an exported `RecoveryAudit` component. The host injects read-only `recovery.has_backup: Secret<Bool>`. A public button's `on press` handler branches on that value and emits the payload-free action `recovery.open_audit` only in the true branch.

Keep the module otherwise well-typed. The compiler must reject the secret control-flow condition with `E501` because the occurrence of the public action would reveal information.
