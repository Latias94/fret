# Route Ω `@fret(1)` App, Studio, and Game HUD Recipes

All recipes below conform to the frozen Route Ω `@fret(1)` specification (`docs/fret-language-spec.md`) and pair with a `fret.toml` manifest.

## 1. App Settings Card

```fret
@fret(1)

export tokens SettingsTokens as st {
    surface: {
        card: Color = #252b36
        action: Color = #304f87
        action_hover: Color = #3a5a99
    }
    text: {
        primary: Color = #f1f4fb
    }
    space: {
        sm: Length = 8dp
        md: Length = 16dp
    }
    radius: {
        md: Length = 8dp
    }
}

export theme evening for SettingsTokens {
    surface: {
        card: #1d222c
    }
}

action save(preset: String, include_history: Bool) = "settings.save"

skin ActionButtonSkin() -> Skin<Layout, Paint> {
    pad_x: 12dp
    pad_y: 8dp
    radius: $st.radius.md
    bg: $st.surface.action
    when .hover && !.disabled {
        bg: $st.surface.action_hover
    }
}

export component SettingsScreen(w: Size = .fill) {
    state include_history: Bool = false

    col(w: w, pad: $st.space.md, gap: $st.space.sm, bg: $st.surface.card, radius: $st.radius.md)
        @theme(apply: evening) {
        row &toggle(
            pad_x: 12dp,
            pad_y: 8dp,
            radius: $st.radius.md,
            bg: $st.surface.action,
            a11y_label: "Toggle export history",
        ) {
            on press => set include_history = !include_history
            text(include_history ? "History included" : "History excluded", color: $st.text.primary)
        }

        row &save_btn(skin: ActionButtonSkin(), a11y_label: "Save settings") {
            export part action_surface: Skin<Paint>
            on press => emit save(preset: "Desktop", include_history: include_history)
            text("Save", color: $st.text.primary) {
                export part caption: Skin<Paint, Typography>
            }
        }
    }
}
```

## 2. Studio Workbench (`split_scope` + `Secret<String>` Safe Field)

```fret
@fret(1)

export struct AxisEntry {
    id: RowKey
    label: String
    value: Number
}

const axes: List<AxisEntry> = [
    { id: 1u64, label: "X", value: 0.25 },
    { id: 2u64, label: "Y", value: 0.50 },
]

fn format_axis(value: Number) -> String {
    let percent = value * 100.0
    f"{percent:.2}%"
}

export component TransformWorkbench(secret_token: Secret<String>) {
    state lead_ratio: Ratio = 0.35

    row(w: 1fr, h: 1fr) @split_scope(axis: .x, ratio <=> lead_ratio, min_lead: 180dp, max_lead: 420dp) {
        col &scene(w: 1fr, h: 1fr, pad: 12dp, gap: 6dp) {
            text("Scene", font_weight: 600)
            // Secret text must carry a proven Extrinsic width and fixed height or single-line truncation.
            text(secret_token, w: 180dp, max_lines: 1, truncate: .ellipsis)
        }

        col &inspector(w: 1fr, h: 1fr, pad: 12dp, gap: 4dp) {
            for entry in axes @key(entry.id) {
                row(w: 1fr, gap: 12dp) {
                    text(entry.label, w: 28dp)
                    text(format_axis(entry.value), w: 1fr)
                }
            }
        }
    }
}
```

## 3. 120 Hz Game HUD (`choreo` + `keyframes` + `rich_text`)

```fret
@fret(1)

export enum ChargeState { Charging, Ready }

action charge() = "hud.charge"

keyframes ready_pulse {
    0% { opacity: 0.65 }
    100% { opacity: 1.0 }
}

export component ChargeHud() {
    state charge_state: ChargeState = .Charging

    choreo pulse(charge_state) {
        from .Charging -> .Ready {
            &trigger {
                play ready_pulse duration: 180ms curve: .linear phase: .enter
            }
        }
    }

    grid(cols: [140dp, 1fr], gap: 12dp, pad: 12dp, bg: #181d2b) {
        text(
            match charge_state {
                .Charging => "Charging"
                .Ready => "Ready"
            },
            color: #b0f1ec,
        )

        frame &trigger(pad_x: 12dp, pad_y: 8dp, a11y_label: "Charge shield") {
            export part trigger_frame: Skin<Paint, Motion>
            on press => {
                set charge_state = .Ready
                emit charge()
            }
            rich_text(rich([span("Hold ", color: #ffffff), span("to charge", color: #b0f1ec)]))
        }
    }
}
```

## Verify a Package

```sh
fret fmt --check
fret check --deny-warnings
fret build
fret preview --entry ChargeHud --check --backend cpu --size 640x320 --format json --out hud.png
```
