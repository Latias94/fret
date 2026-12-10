# `@fret(1)` App, Studio, and Game HUD Recipes

All recipes below conform to the frozen `@fret(1)` specification (`docs/fret-language-spec.md`) and pair with a `fret.toml` manifest.

## 1. App Settings Card

```fret
@fret(1)

export tokens SettingsTokens as st {
    surface {
        card: Color = #252b36
        action: Color = #304f87
        action_hover: Color = #3a5a99
    }
    text {
        primary: Color = #f1f4fb
    }
    space {
        sm: Length = 8dp
        md: Length = 16dp
    }
    radius {
        md: Length = 8dp
    }
}

export theme evening for SettingsTokens {
    surface {
        card = #1d222c
    }
}

action save(preset: String, include_history: Bool) = "settings.save"

skin ActionButtonSkin {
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

        row &save_btn(skin: ActionButtonSkin, a11y_label: "Save settings") as export part action_surface: Skin<Paint> {
            on press => emit save(preset: "Desktop", include_history: include_history)
            text("Save", color: $st.text.primary) as export part caption: Skin<Paint, Typography>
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

    col(w: 480dp, h: 240dp, pad: 12dp, gap: 6dp, split_scope: { ratio: lead_ratio, min: 120dp, max: 240dp }) {
        row(w: 1fr, gap: 12dp, align_y: .center) {
            text("API Token", w: .split_lead, font_weight: 600)
            // Secret text must carry a proven extrinsic width and single-line truncation.
            text(secret_token, w: 180dp, truncate: true)
        }

        for entry in axes key entry.id {
            row(w: 1fr, gap: 12dp, align_y: .center) {
                text(entry.label, w: .split_lead)
                text(format_axis(entry.value), w: 1fr)
            }
        }
    }
}
```

## 3. 120 Hz Game HUD (`choreography` + `keyframes` + `rich_text`)

```fret
@fret(1)

export enum ChargeState { Charging, Ready }

action charge() = "hud.charge"

keyframes ready_pulse {
    from { opacity: 0.65 }
    to { opacity: 1.0 }
}

export component ChargeHud() {
    state charge_state: ChargeState = .Charging

    choreography pulse(charge_state) {
        from .Charging -> .Ready {
            &trigger {
                play ready_pulse duration: 180ms curve: .linear phase: .enter
            }
        }
    }

    grid(cols: [140dp, 1fr], gap: 12dp, pad: 12dp, bg: #181d2b) {
        text(
            match charge_state {
                .Charging => "Charging",
                .Ready => "Ready",
            },
            color: #b0f1ec,
        )

        // Production interactive HUD hold-to-confirm controls bind a `wraps headless::*` controller
        // for hold progress, cancellation, and keyboard/gamepad activation; this minimal recipe triggers on press.
        frame &trigger(pad_x: 12dp, pad_y: 8dp, a11y_label: "Charge shield") as export part trigger_frame: Skin<Paint, Motion> {
            on press => {
                set charge_state = .Ready
                emit charge()
            }
            rich_text(rich([span("Tap ", color: #ffffff), span("to charge", color: #b0f1ec)]))
        }
    }
}
```

## Verify a Module or Package

```sh
# Frozen @fret(1) compile / format / .fretb verification (active today via fret-compiler):
cargo test -p fret-compiler --test skill_examples

# CLI / preview commands (Wave 4 cuts `fret fmt`, `fret check`, `fret build`, and `fret preview` over to fret-compiler):
fret fmt src/hud.fret --check
fret check src/hud.fret --deny-warnings
fret preview src/hud.fret --entry ChargeHud --check --backend cpu --size 640x320 --format json --out hud.png
```
