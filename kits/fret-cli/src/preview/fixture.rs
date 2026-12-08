use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use fret_core::{
    UiTree,
    layout::{Direction, Length, ViewportMetrics},
    text::{Blob, TextLayoutCache},
};
use fret_data::{
    BlueprintError, ColorScheme, DataStore, PathOrigin, PropExpr, SurfaceEnvironment, UiBlueprint,
    UiValue,
    blueprint::BlueprintManifest,
    i18n::{L10nRequest, Localizer, PseudoLocalizer},
    patch::MountedBlueprint,
};
use fret_render::{Color, TextureId};
use fret_tooling::oracle::OracleRepro;
use serde::Serialize;
use serde_json::Value;

use super::{CliResult, PreviewOptions, PreviewReport, PreviewTheme, RUNTIME_PHASES};

#[derive(Debug, Serialize)]
pub(super) struct Fixture {
    logical_size: [u32; 2],
    pub(super) pixel_size: [u32; 2],
    pub(super) scale: f32,
    theme: PreviewTheme,
    font: &'static str,
    locale: &'static str,
    rtl: bool,
    pseudo_l10n: bool,
    pub(super) frames: u32,
    pub(super) sampled_frames: u32,
    text_scale: f32,
    step_ms: u32,
}

impl Fixture {
    pub(super) fn new(options: &PreviewOptions) -> CliResult<Self> {
        if !options.scale.is_finite() || options.scale <= 0.0 || options.size.contains(&0) {
            return Err("preview size and scale must be finite and positive".into());
        }
        if !options.text_scale.is_finite()
            || options.text_scale <= 0.0
            || options.text_scale > f32::MAX / 16.0
        {
            return Err("preview text scale must yield a finite, positive root font size".into());
        }
        let pixels = options
            .size
            .map(|size| (f64::from(size) * f64::from(options.scale)).round());
        // Bound the raster target and the larger working image used for compositing.
        if !pixels.into_iter().all(|n| (1.0..=8192.0).contains(&n))
            || pixels[0] * pixels[1] > 16_777_216.0
        {
            return Err(
                "preview requires 1–8192 physical pixels per side and at most 16 Mi pixels".into(),
            );
        }
        let locale = match (options.rtl, options.pseudo_l10n) {
            (false, false) => "en-US",
            (true, false) => "ar",
            (false, true) => "en-XA",
            (true, true) => "ar-XB",
        };
        Ok(Self {
            logical_size: options.size,
            pixel_size: pixels.map(|n| n as u32),
            scale: options.scale,
            theme: options.theme,
            font: "Noto Sans",
            locale,
            rtl: options.rtl,
            pseudo_l10n: options.pseudo_l10n,
            // The follow-up frames also flush bindings that sample the preceding layout.
            frames: 3,
            sampled_frames: 0,
            text_scale: options.text_scale,
            step_ms: 16,
        })
    }

    pub(super) fn oracle_repro(&self) -> OracleRepro {
        let theme = match self.theme {
            PreviewTheme::Light => "light",
            PreviewTheme::Dark => "dark",
            PreviewTheme::HighContrast => "high-contrast",
        };
        OracleRepro {
            viewport: self.logical_size,
            theme: theme.into(),
            text_scale: self.text_scale,
            warmup_frames: self.frames,
            sampled_frames: self.sampled_frames,
            steps: Vec::new(),
        }
    }

    pub(super) fn step_seconds(&self) -> f32 {
        self.step_ms as f32 / 1000.0
    }

    pub(super) fn environment(&self, viewport: ViewportMetrics) -> SurfaceEnvironment {
        let mut env = SurfaceEnvironment::new(viewport, self.scale, self.scale);
        env.color_scheme = Some(match self.theme {
            PreviewTheme::Light => ColorScheme::Light,
            PreviewTheme::Dark | PreviewTheme::HighContrast => ColorScheme::Dark,
        });
        env.high_contrast = matches!(self.theme, PreviewTheme::HighContrast);
        env
    }

    pub(super) fn apply_named_themes(
        &self,
        blueprint: &UiBlueprint,
        mounted: &mut MountedBlueprint,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BlueprintError> {
        let is_contrast = |node: &fret_data::BlueprintNode| {
            node.prop("high-contrast")
                .is_some_and(|prop| matches!(prop.value, PropExpr::Literal(UiValue::Bool(true))))
        };
        let palette = match self.theme {
            PreviewTheme::Light => "light",
            PreviewTheme::Dark | PreviewTheme::HighContrast => "dark",
        };
        let mut scopes = BTreeMap::<_, Vec<_>>::new();
        for theme in blueprint.declarations("theme") {
            scopes
                .entry(blueprint.namespace(theme.span.file_id))
                .or_default()
                .push(theme);
        }
        let qualified = |node: &fret_data::BlueprintNode| {
            node.arg(0).and_then(|name| name.as_str()).map(|name| {
                blueprint
                    .canonical_name(node.span.file_id, name)
                    .into_owned()
                    .into()
            })
        };
        let mut palettes = Vec::new();
        let mut contrast = Vec::new();
        for scoped in scopes.values() {
            let themes = || scoped.iter().rev().copied();
            let system_palette = themes().any(|node| {
                node.prop("color-scheme").and_then(|prop| prop.as_str()) == Some(palette)
            });
            let named_palette = (!system_palette)
                .then(|| {
                    themes().find(|node| {
                        node.arg(0).and_then(|arg| arg.as_str()) == Some(palette)
                            && node.prop("color-scheme").is_none()
                            && !is_contrast(node)
                    })
                })
                .flatten();
            palettes.extend(named_palette.and_then(qualified));
            if matches!(self.theme, PreviewTheme::HighContrast) {
                let system = themes().find(|node| is_contrast(node));
                let named = themes().find(|node| {
                    matches!(
                        node.arg(0).and_then(|arg| arg.as_str()),
                        Some("high-contrast" | "high_contrast")
                    ) && node.prop("color-scheme").is_none()
                });
                // A manually selected palette must still be below the contrast overrides.
                let selected = match system {
                    Some(_) if named_palette.is_some() => system,
                    None => named,
                    Some(_) => None,
                };
                contrast.extend(selected.and_then(qualified));
            }
        }
        if !palettes.is_empty() || !contrast.is_empty() {
            mounted.set_themes(tree, store, palettes.into_iter().chain(contrast))?;
        }
        Ok(())
    }

    pub(super) fn rtl(&self) -> bool {
        self.rtl
    }

    pub(super) fn install_locale(&self, tree: &mut UiTree, store: &mut DataStore) -> Localizations {
        self.install_locale_with(tree, store, self.rtl, 0)
    }

    pub(super) fn set_live_rtl(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        rtl: bool,
        revision: u64,
    ) {
        let _ = self.install_locale_with(tree, store, rtl, revision);
    }

    fn install_locale_with(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        rtl: bool,
        revision: u64,
    ) -> Localizations {
        let direction = if rtl { Direction::Rtl } else { Direction::Ltr };
        let locale = match (rtl, self.pseudo_l10n) {
            (false, false) => "en-US",
            (true, false) => "ar",
            (false, true) => "en-XA",
            (true, true) => "ar-XB",
        };
        tree.set_root_language(direction, Some(locale.into()));
        let lookups = Localizations::default();
        let localizer = FixtureLocalizer {
            revision,
            locale,
            direction,
            pseudo: self.pseudo_l10n,
            lookups: Arc::clone(&lookups),
        };
        let localizer: Box<dyn Localizer> = if self.pseudo_l10n {
            Box::new(PseudoLocalizer::new(localizer, direction))
        } else {
            Box::new(localizer)
        };
        store.set_localizer(Some(localizer));
        lookups
    }
}

pub(super) fn text_cache() -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    let mut builtin = fret_ui_assets::BuiltinAssetProvider::new();
    for uri in [
        "@fret-ui/app/fonts/InterVariable.ttf",
        "@fret-ui/app/fonts/JetBrainsMonoVariable.ttf",
    ] {
        if let fret_data::asset::AssetStatus::Ready { bytes, .. } =
            fret_data::asset::AssetProvider::fetch(&mut builtin, uri)
        {
            let blob = match bytes {
                fret_data::asset::AssetBytes::Static(bytes) => Blob::new(Arc::new(bytes)),
                fret_data::asset::AssetBytes::Shared(bytes) => Blob::new(Arc::new(bytes)),
            };
            text.register_font_blob(blob);
        }
    }
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    text
}

pub(super) type Localizations = Arc<Mutex<BTreeSet<String>>>;

struct FixtureLocalizer {
    revision: u64,
    locale: &'static str,
    direction: Direction,
    pseudo: bool,
    lookups: Localizations,
}

impl Localizer for FixtureLocalizer {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn locale(&self) -> &str {
        self.locale
    }

    fn direction(&self) -> Direction {
        self.direction
    }

    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        let mut name = String::new();
        if let Some(domain) = request.domain {
            name.push_str(domain);
            name.push_str("::");
        }
        name.push_str(request.key);
        if let Some(attr) = request.attr {
            name.push('.');
            name.push_str(attr);
        }
        self.lookups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(name);
        if self.pseudo {
            // A message key supplies representative text when the host catalog is absent.
            out.push_str(request.key);
            for (_, arg) in request.args() {
                if let Some(value) = arg.as_str() {
                    out.push(' ');
                    out.push_str(value);
                }
            }
        }
        self.pseudo
    }
}

pub(super) fn install_data(
    store: &mut DataStore,
    blueprint: &UiBlueprint,
    manifest: &BlueprintManifest,
    data: Option<&Value>,
) -> CliResult<BTreeSet<String>> {
    let extern_types: BTreeMap<_, _> = blueprint
        .declarations("extern")
        .filter_map(|node| {
            let name = node.arg(0)?.as_str()?;
            let kind = node
                .arg(1)
                .or_else(|| node.prop("@type"))
                .and_then(|entry| entry.as_str())?;
            let nullable = node.prop("@nullable").is_some() || kind.ends_with('?');
            Some((name, (kind, nullable)))
        })
        .collect();
    let mut supplied = BTreeSet::new();
    if let Some(data) = data {
        let values = data
            .as_object()
            .ok_or("preview mock data must be a JSON object")?;
        let mut paths: BTreeMap<_, _> = values
            .iter()
            .map(|(path, value)| (path.as_str(), value))
            .collect();
        let used_paths = manifest.read_paths.iter().chain(&manifest.write_paths);
        for path in used_paths.filter(|path| !path.instance_local && host_path(&path.name)) {
            if let std::collections::btree_map::Entry::Vacant(entry) =
                paths.entry(path.name.as_str())
                && let Some(value) = path
                    .name
                    .split('.')
                    .try_fold(data, |value, part| value.get(part))
            {
                entry.insert(value);
            }
        }

        for (path, value) in paths {
            if !host_path(path) {
                return Err(format!("preview data key {path:?} must name a host path").into());
            }
            let kind = extern_types.get(path).map(|(kind, _)| *kind);
            let value = mock_value(value, kind)
                .map_err(|error| format!("preview data {path:?}: {error}"))?;
            let id = store.path(path);
            let _ = store.set(id, value);
            supplied.insert(path.to_owned());
        }
    }

    // Strict @fret(1) conditions and ternaries reject Null on non-nullable Bool externs.
    // Seed unprovided host Bool paths with false without marking them supplied so
    // missing_host_data still reports them as host_data coverage limits.
    for (path, (kind, nullable)) in extern_types {
        if !nullable
            && kind.eq_ignore_ascii_case("bool")
            && host_path(path)
            && !supplied.contains(path)
            && store.find_path(path).and_then(|id| store.get(id)).is_none()
        {
            let id = store.path(path);
            let _ = store.set(id, UiValue::Bool(false));
        }
    }
    Ok(supplied)
}

fn host_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('$') && path != "ui.input.device"
}

fn mock_value(value: &Value, kind: Option<&str>) -> CliResult<UiValue> {
    let number = |value: &Value| value.as_f64().filter(|value| value.is_finite());
    let scalar = |value: &Value| {
        number(value)
            .map(|value| value as f32)
            .filter(|value| value.is_finite())
    };
    let vector = |size| {
        let parts = value.as_array().filter(|parts| parts.len() == size)?;
        parts.iter().map(scalar).collect::<Option<Vec<_>>>()
    };
    let base_kind = kind.map(|kind| kind.trim_end_matches('?'));
    let typed = match base_kind {
        Some("float" | "Float" | "f32" | "f64") => number(value).map(UiValue::F64),
        Some("vec2" | "Vec2") => vector(2)
            .and_then(|parts| parts.try_into().ok())
            .map(UiValue::Vec2),
        Some("vec3" | "Vec3") => vector(3)
            .and_then(|parts| parts.try_into().ok())
            .map(UiValue::Vec3),
        Some("vec4" | "Vec4") => vector(4)
            .and_then(|parts| parts.try_into().ok())
            .map(UiValue::Vec4),
        Some("color" | "Color") => value.as_str().and_then(Color::from_hex).map(UiValue::Color),
        Some("length" | "Length") => scalar(value).map(|value| UiValue::Length(Length::Px(value))),
        Some("texture" | "Texture") => value
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .map(|id| UiValue::Texture(TextureId(id))),
        _ => None,
    };
    if let Some(value) = typed {
        return Ok(value);
    }
    Ok(match value {
        Value::Null => UiValue::Null,
        Value::Bool(value) => UiValue::Bool(*value),
        Value::String(value) => UiValue::Str(value.as_str().into()),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                UiValue::I64(value)
            } else if let Some(value) = value.as_u64() {
                UiValue::U64(value)
            } else {
                UiValue::F64(
                    value
                        .as_f64()
                        .filter(|value| value.is_finite())
                        .ok_or("number is outside the finite f64 range")?,
                )
            }
        }
        Value::Array(values) => UiValue::List(
            values
                .iter()
                .map(|value| mock_value(value, None))
                .collect::<CliResult<Vec<_>>>()?
                .into(),
        ),
        Value::Object(fields) => UiValue::Object(Arc::new(
            fields
                .iter()
                .map(|(key, value)| Ok((key.as_str().into(), mock_value(value, None)?)))
                .collect::<CliResult<_>>()?,
        )),
    })
}

pub(super) fn missing_host_data<'a>(
    manifest: &'a BlueprintManifest,
    store: &DataStore,
    mock: &BTreeSet<String>,
) -> BTreeSet<&'a str> {
    manifest
        .read_paths
        .iter()
        .filter_map(|path| {
            let name = path.name.as_str();
            (!path.instance_local
                && host_path(name)
                && !mock.contains(name)
                && store.find_path(name).and_then(|id| store.origin(id)) == Some(PathOrigin::Host))
            .then_some(name)
        })
        .collect()
}

pub(super) fn report_limits(
    report: &mut PreviewReport,
    missing: &BTreeSet<&str>,
    localizations: &Localizations,
) {
    for &name in missing {
        report.limit(RUNTIME_PHASES, "host_data", name, None);
    }
    let lookups = localizations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for lookup in lookups.iter() {
        report.limit(RUNTIME_PHASES, "localization_catalog", lookup, None);
    }
}
