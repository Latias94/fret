mod common;
#[cfg(not(target_arch = "wasm32"))]
#[path = "../fixtures/cpu_preview.rs"]
mod cpu_preview;
#[cfg(not(target_arch = "wasm32"))]
mod datetime_skins;
#[cfg(not(target_arch = "wasm32"))]
mod family1_skins;
#[cfg(not(target_arch = "wasm32"))]
mod family2_skins;
#[cfg(not(target_arch = "wasm32"))]
mod family3_skins;
#[cfg(not(target_arch = "wasm32"))]
mod family4_skins;
#[cfg(not(target_arch = "wasm32"))]
mod family5_skins;
#[cfg(not(target_arch = "wasm32"))]
mod family6_skins;
mod game_assets;
#[cfg(not(target_arch = "wasm32"))]
mod official_l10n;
#[cfg(not(target_arch = "wasm32"))]
mod plan14a_studio_hud;
mod skin_14b;
mod skin_app_virtual;
mod skin_game_suite;
mod skin_studio_canvas;
mod studio_tokens;
mod wave22_rem_icons;
mod wave4b_text_tabs_skins;
mod wave5b_value_skins;
mod wave6b_data_studio_skins;

#[path = "../fixtures/packages.rs"]
mod package_fixtures;
