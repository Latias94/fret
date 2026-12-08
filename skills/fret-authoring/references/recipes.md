# App, Studio and Game HUD recipes

## App settings card

Save as `settings.fret` and mount `SettingsScreen`. A palette supplies semantic tokens and the caller can pass a `Size`. The toggle stays local until Save emits `settings.save` with its named fields. Register that action ID when embedding the screen.

```fret
@fret(1)
export theme evening {
    @tokens {
        export surface.card: Color = #252b36
        export text.primary: Color = #f1f4fb
    }
}

action save(preset: String, include_history: Bool) = "settings.save"

style (.settings-action) {
    padding: 8px
    bg: #304f87
    :hover {
        bg: #3a5a99
    }
}

export template SettingsScreen {
    param width: Size = auto
    state include_history: Bool = false

    col @theme(apply: evening) {
        width: width
        padding: 16px
        gap: 8px
        bg: $(surface.card)
        base_button {
            aria-label: "Toggle export history"
            on press => set include_history = !include_history
            text(include_history ? "History included" : "History excluded") {
                color: $(text.primary)
            }
        }
        base_button {
            class: "settings-action"
            aria-label: "Save settings"
            on press => emit save(preset: "Desktop", include_history: include_history)
            text("Save") {
                export @part(caption)
                color: $(text.primary)
            }
        }
    }
}
```

## Studio workbench

Save as `studio.fret` and mount `TransformWorkbench` with the embedded Studio package. Give the split pane a local writer and key inspector rows by stable IDs. The generic inspector receives caller-owned formatting through a typed slot.

```fret
@fret(1)
import { SplitPanel } from "@fret-ui/studio/components/split_panel.fret"

export(package) struct InspectorEntry<T> {
    id: RowKey
    label: String
    value: T
}

type Entries<T> = List<InspectorEntry<T>>

const axes: Entries<Number> = [
    { id: "x", label: "X", value: 0.25 },
    { id: "y", label: "Y", value: 0.5 },
]

fn format_axis(value: Number) -> String {
    let percent = value * 100
    f"{percent:.2}%"
}

template Inspector<T> {
    param entries: Entries<T>
    col {
        gap: 4px
        for entry in (entries) key (entry.id) {
            row {
                gap: 12px
                text(entry.label)
                slot reading(entry)
            }
        }
    }
}

export template TransformWorkbench {
    state split: Number = 0.4
    SplitPanel(ratio <=> split, min_first: 120, min_second: 160) {
        root {
            height: 240px
        }
        slot first {
            text("Scene")
        }
        slot second {
            Inspector::<Number>(entries: axes) {
                slot reading(entry) {
                    text(format_axis(entry.value))
                }
            }
        }
    }
}
```

## Game HUD

Save as `charge_hud.fret` and mount `ChargeHud`. The headless hold control owns the threshold. Each successful hold pulses the retained trigger and emits one no-payload `hud.charge` action. Register that ID when embedding the HUD.

```fret
@fret(1)
export enum ChargeState { Charging, Ready }
action charge() = "hud.charge"
keyframes ready_pulse {
    from {
        opacity: 0.65
    }
    to {
        opacity: 1
    }
}

export template ChargeHud {
    state charge_state: ChargeState = Charging
    state pulse_seq: Int = 0
    grid {
        columns: [minmax(120px, auto), 1fr]
        gap: 12px
        padding: 12px
        bg: #181d2b
        text(match (charge_state) { Charging => "Charging", Ready => "Ready" }) {
            color: #b0f1ec
        }
        hold_button {
            hold-duration: 650ms
            box @part(trigger) {
                @animation(
                    frames: ready_pulse,
                    track: "charge",
                    duration: 180ms,
                    curve: "linear",
                    restart: pulse_seq
                )
                aria-label: "Charge shield"
                on press => {
                    set charge_state = ChargeState::Ready
                    set pulse_seq = pulse_seq + 1
                    emit charge()
                }
                rich_text(
                    rich_spans([span("Hold ", color: #fff), span("to charge", color: #b0f1ec)]),
                )
            }
        }
    }
}
```

For device-specific prompts, register the glyph and accessible alt for the action in the host and add `input_prompt(charge)` to the span list. For localizable text, give the Fluent message a named `inline` slot for the prompt so translations can place it in reading order.

## Verify a recipe

Use the file and entry named above in all three commands. For example, verify the Studio workbench with:

```sh
fret fmt studio.fret --check
fret check studio.fret --builtin --entry TransformWorkbench --deny-warnings
fret preview studio.fret --builtin --entry TransformWorkbench --check --backend cpu --size 640x320 --format json --out studio.png
```

Inspect the preview report and PNG. In an interactive host, exercise Save's field payload, the splitter's writer and row identity, and the HUD's threshold, repeat activation and reduced-motion behavior.
