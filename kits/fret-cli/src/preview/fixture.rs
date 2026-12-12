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
    ColorScheme, DataStore, PathOrigin, PathPrivacy, SurfaceEnvironment, UiBlueprint, UiValue,
    blueprint::BlueprintManifest,
    i18n::{InputPrompt, L10nRequest, Localizer},
    patch::MountedBlueprint,
    runtime::FretBundle,
};
use fret_render::{Color, TextureId};
use fret_tooling::oracle::OracleRepro;
use fret_tooling::syntax::{
    ast::{self, AstNode as _},
    decode_string_literal,
};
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
        let mut env = SurfaceEnvironment::new(viewport, self.scale, self.scale)
            .with_font_scale(self.text_scale);
        env.color_scheme = Some(match self.theme {
            PreviewTheme::Light => ColorScheme::Light,
            PreviewTheme::Dark | PreviewTheme::HighContrast => ColorScheme::Dark,
        });
        env.high_contrast = matches!(self.theme, PreviewTheme::HighContrast);
        env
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
            lookups: Arc::clone(&lookups),
        };
        store.set_localizer(Some(Box::new(localizer)));
        lookups
    }
}

pub(super) fn text_cache() -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    let mut builtin = fret_ui_assets::BuiltinAssetProvider::new();
    for uri in [
        "@fret_ui/app/fonts/InterVariable.ttf",
        "@fret_ui/app/fonts/JetBrainsMonoVariable.ttf",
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

    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }

    fn input_prompt(&self, action: &str, _: &str, _: bool) -> Option<InputPrompt> {
        self.lookups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(action.to_owned());
        None
    }
}

pub(super) fn install_data(
    store: &mut DataStore,
    blueprint: &UiBlueprint,
    bundle: Option<&FretBundle>,
    manifest: &BlueprintManifest,
    data: Option<&Value>,
) -> CliResult<BTreeSet<String>> {
    // The verified v1 HostBusBindings flags include taint propagated through
    // aliases and composite types. The source supplies the spelling of host keys.
    const SECRET_EXTERN_FLAGS: u16 = (1 << 1) | (1 << 2);
    let secret_externs = bundle
        .and_then(FretBundle::host_bus)
        .map_or_else(BTreeSet::new, |bus| {
            (0..bus.header.extern_count as usize)
                .filter_map(|index| bus.extern_slot(index))
                .filter(|slot| slot.flags & SECRET_EXTERN_FLAGS != 0)
                .map(|slot| slot.key_hash)
                .collect()
        });
    let mut extern_types = BTreeMap::new();
    let mut private_paths = BTreeSet::new();
    for snapshot in &blueprint.source_snapshots {
        let source = std::str::from_utf8(snapshot.bytes())?;
        let Some(module) = super::source_module(source) else {
            continue;
        };
        for declaration in module
            .items()
            .filter_map(|item| ast::Extern::cast(item.syntax().clone()))
        {
            let Some(symbol) = declaration.name().and_then(|name| name.segments().next()) else {
                continue;
            };
            let name = declaration
                .host_name()
                .and_then(|token| decode_string_literal(token.text()))
                .unwrap_or_else(|| symbol.text().to_owned());
            let Some(mut ty) = declaration.type_expr().filter(|_| host_path(&name)) else {
                continue;
            };
            if ty
                .name()
                .and_then(|name| name.segments().next())
                .is_some_and(|name| name.text() == "Secret")
                && let Some(inner) = ty.arguments().and_then(|args| args.types().next())
            {
                ty = inner;
            }
            let kind = ty
                .name()
                .and_then(|name| name.segments().next())
                .map(|token| token.text().to_owned());
            let path = store.path(&name);
            if secret_externs.contains(&fret_tooling::project::blake3_64(name.as_bytes())) {
                let _ = store.set_privacy(path, PathPrivacy::Secret);
                private_paths.insert(name.clone());
            }
            extern_types.insert(name, (kind, ty.is_nullable()));
        }
    }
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
            let kind = extern_types.get(path).and_then(|(kind, _)| kind.as_deref());
            let value = mock_value(value, kind)
                .map_err(|error| format!("preview data {path:?}: {error}"))?;
            let id = store.path(path);
            // Fixtures accept both dotted paths and nested objects. Preserve the
            // verified privacy contract even when the fixture repeats a value.
            if private_paths.iter().any(|private| {
                path.strip_prefix(private.as_str())
                    .or_else(|| private.strip_prefix(path))
                    .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
            }) {
                let _ = store.set_privacy(id, PathPrivacy::Secret);
            }
            let _ = store.set(id, value);
            supplied.insert(path.to_owned());
        }
    }

    // Seed missing non-nullable conditions while keeping host_data coverage visible.
    for (path, (kind, nullable)) in extern_types {
        if !nullable
            && kind.as_deref() == Some("Bool")
            && !supplied.contains(&path)
            && let Some(id) = store.find_path(&path)
            && store.get(id).is_none_or(|value| value == &UiValue::Null)
        {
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
    let typed = match kind {
        Some("Number" | "Ratio" | "RatioScale" | "Angle" | "Duration") => {
            number(value).map(UiValue::F64)
        }
        Some("u64") => value.as_u64().map(UiValue::U64),
        Some("Vec2") => vector(2)
            .and_then(|parts| parts.try_into().ok())
            .map(UiValue::Vec2),
        Some("Vec3") => vector(3)
            .and_then(|parts| parts.try_into().ok())
            .map(UiValue::Vec3),
        Some("Vec4") => vector(4)
            .and_then(|parts| parts.try_into().ok())
            .map(UiValue::Vec4),
        Some("Color") => value.as_str().and_then(Color::from_hex).map(UiValue::Color),
        Some("Length") => scalar(value).map(|value| UiValue::Length(Length::Px(value))),
        Some("Texture") => value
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
    mounted: &MountedBlueprint,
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
                && store.find_path(name).is_some_and(|id| {
                    store.origin(id) == Some(PathOrigin::Host) && mounted.reads_path(id)
                }))
            .then_some(name)
        })
        .collect()
}

pub(super) fn report_limits(
    report: &mut PreviewReport,
    missing: &BTreeSet<&str>,
    localizations: &Localizations,
    bundle: Option<&FretBundle>,
) {
    for &name in missing {
        report.limit(RUNTIME_PHASES, "host_data", name, None);
    }
    let lookups = localizations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for lookup in lookups.iter() {
        report.limit(RUNTIME_PHASES, "input_prompt", lookup, None);
    }
    if report.fixture.pseudo_l10n
        && let Some(bundle) = bundle
    {
        let mut locales = (0..=u16::MAX)
            .map_while(|id| bundle.locale(id))
            .filter(|locale| !locale.is_empty())
            .peekable();
        let locale = report.fixture.locale;
        if locales.peek().is_some() && !locales.any(|entry| entry.eq_ignore_ascii_case(locale)) {
            report.limit(RUNTIME_PHASES, "localization_catalog", locale, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mocked_extern_privacy_uses_verified_alias_and_nested_field_taint() {
        let blueprint = fret_data::blueprint::parse_blueprint(
            r#"@fret(1)
type Password = Secret<String>
struct Credentials { code: Password }
struct Account { credentials: Credentials }
extern readonly direct: Password = "host.direct"
extern readonly account: Account = "host.account"
extern readonly label: String = "host.label"
export component Main() { row() }
"#,
        )
        .unwrap();
        let compiled = blueprint.clone().compile(&[]).unwrap();
        let bundle =
            FretBundle::from_fretb(compiled.fretb_bytes().unwrap(), &Default::default()).unwrap();
        let manifest = compiled.manifest("Main").unwrap();
        let mut store = DataStore::new();
        let data = serde_json::json!({
            "host.direct": "secret",
            "host.account": {"credentials": {"code": "secret"}},
            "host.account.credentials.code": "secret",
            "host": {"direct": "secret"},
            "host.label": "visible"
        });
        install_data(
            &mut store,
            &blueprint,
            Some(&bundle),
            &manifest,
            Some(&data),
        )
        .unwrap();
        for name in [
            "host.direct",
            "host.account",
            "host.account.credentials.code",
            "host",
        ] {
            let path = store.find_path(name).unwrap();
            assert_eq!(store.privacy(path), Some(PathPrivacy::Secret));
            assert!(store.public_value(path).is_none());
        }
        let public = store.find_path("host.label").unwrap();
        assert_eq!(store.privacy(public), Some(PathPrivacy::Public));
        assert!(store.public_value(public).is_some());
    }
}
