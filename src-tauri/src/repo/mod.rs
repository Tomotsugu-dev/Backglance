pub mod activities;
pub mod ai_summaries;
pub mod app_icons;
pub mod classification;
pub mod history_filter;
pub mod plugins;
pub mod process_paths;
pub mod purge;
pub mod relink;
pub mod reports;
pub mod settings;
pub mod sync;
// TODO: remove this allow once a Tauri command uses the module; until then only tests call it
#[allow(dead_code)]
pub mod timeline;
pub mod ui_state;

#[cfg(test)]
pub mod test_util;
