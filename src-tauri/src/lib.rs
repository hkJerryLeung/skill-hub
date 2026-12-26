mod archive;
mod categorizer;
mod detached;
pub mod local_scout;
mod market;
mod preview;
mod scanner;
mod settings;
mod transfer;

use local_scout::{LocalSkillModel, SkillScoutRequest, SkillScoutResponse};
use market::RemoteMarketEntry;
use preview::PreviewRoots;
use scanner::{AgentTarget, SkillInfo};
use settings::{AppInfo, AppSettings, BrowserSessionState};
use tauri::{Manager, Runtime};

fn focus_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[tauri::command]
fn scan_skills(roots: tauri::State<'_, PreviewRoots>) -> Result<Vec<SkillInfo>, String> {
    let skills = scanner::scan_all_skills();
    roots.replace(skills.as_deref().unwrap_or_default());
    skills
}

#[tauri::command]
async fn read_skill_preview(
    skill_path: String,
    relative_path: String,
    roots: tauri::State<'_, PreviewRoots>,
) -> Result<tauri::ipc::Response, String> {
    let expected = roots.lookup(&skill_path)?;
    tauri::async_runtime::spawn_blocking(move || {
        preview::read(skill_path.as_ref(), &expected, relative_path.as_ref())
            .map(tauri::ipc::Response::new)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn read_skill_content(skill_path: String) -> Result<String, String> {
    scanner::read_skill_content(&skill_path)
}

#[tauri::command]
fn list_skill_files(skill_path: String) -> Vec<String> {
    scanner::list_skill_files(&skill_path)
}

#[tauri::command]
fn get_agent_targets() -> Vec<AgentTarget> {
    scanner::get_agent_paths()
}

#[tauri::command]
fn fetch_remote_market(
    source: String,
    force_refresh: Option<bool>,
) -> Result<Vec<RemoteMarketEntry>, String> {
    market::fetch_remote_market(&source, force_refresh.unwrap_or(false))
}

#[tauri::command]
async fn detect_local_skill_models() -> Result<Vec<LocalSkillModel>, String> {
    tauri::async_runtime::spawn_blocking(local_scout::detect_local_skill_models)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn chat_with_local_skill_scout(
    request: SkillScoutRequest,
) -> Result<SkillScoutResponse, String> {
    tauri::async_runtime::spawn_blocking(move || local_scout::chat_with_local_skill_scout(request))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn get_app_settings() -> Result<AppSettings, String> {
    settings::load_settings_from_path(&settings::settings_path()?)
}

#[tauri::command]
fn get_default_app_settings() -> AppSettings {
    AppSettings::default()
}

#[tauri::command]
fn save_app_settings(settings_payload: AppSettings) -> Result<AppSettings, String> {
    settings::save_settings(&settings_payload)
}

#[tauri::command]
fn reconcile_shared_library_targets() -> Result<String, String> {
    scanner::reconcile_shared_library_targets()
}

#[tauri::command]
fn get_browser_session_state() -> Result<BrowserSessionState, String> {
    settings::load_browser_session_state()
}

#[tauri::command]
fn save_browser_session_state(session: BrowserSessionState) -> Result<(), String> {
    settings::save_browser_session_state(&session)
}

#[tauri::command]
fn get_app_info() -> Result<AppInfo, String> {
    Ok(AppInfo {
        product_name: String::from("Skill Gate"),
        version: env!("CARGO_PKG_VERSION").to_string(),
        settings_path: settings::settings_path()?.to_string_lossy().to_string(),
        session_path: settings::session_path()?.to_string_lossy().to_string(),
    })
}

#[tauri::command]
fn install_skill(source_path: String, target_agent: String) -> Result<String, String> {
    scanner::install_skill(&source_path, &target_agent)
}

#[tauri::command]
fn install_skill_to_shared_category(
    source_path: String,
    category_slug: String,
) -> Result<String, String> {
    scanner::install_skill_to_shared_category(&source_path, &category_slug)
}

#[tauri::command]
fn install_skill_from_github(
    github_url: String,
    target_agent: String,
    skill_name: Option<String>,
    market_source: Option<String>,
    market_url: Option<String>,
) -> Result<String, String> {
    market::install_skill_from_github(
        &github_url,
        &target_agent,
        skill_name.as_deref(),
        market_source.as_deref(),
        market_url.as_deref(),
    )
}

#[tauri::command]
fn uninstall_skill(skill_path: String) -> Result<String, String> {
    scanner::uninstall_skill(&skill_path)
}

#[tauri::command]
fn move_skill_to_bin(skill_path: String) -> Result<String, String> {
    scanner::move_skill_to_bin(&skill_path)
}

#[tauri::command]
fn batch_migrate_skills(
    skills: Vec<SkillInfo>,
    target_agent: String,
) -> Result<scanner::MigrationReport, String> {
    scanner::batch_migrate_skills(skills, &target_agent)
}

#[tauri::command]
fn move_shared_skill_to_category(
    skill_path: String,
    category_slug: String,
) -> Result<String, String> {
    scanner::move_shared_skill_to_category(&skill_path, &category_slug)
}

#[tauri::command]
fn auto_categorize_shared_skills(
    skill_paths: Vec<String>,
) -> Result<scanner::ClassificationReport, String> {
    scanner::auto_categorize_shared_skills(skill_paths)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(PreviewRoots::default())
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            focus_main_window(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            scan_skills,
            read_skill_content,
            read_skill_preview,
            list_skill_files,
            get_agent_targets,
            fetch_remote_market,
            detect_local_skill_models,
            chat_with_local_skill_scout,
            get_app_settings,
            get_default_app_settings,
            save_app_settings,
            reconcile_shared_library_targets,
            get_browser_session_state,
            save_browser_session_state,
            get_app_info,
            install_skill,
            install_skill_to_shared_category,
            install_skill_from_github,
            uninstall_skill,
            move_skill_to_bin,
            batch_migrate_skills,
            move_shared_skill_to_category,
            auto_categorize_shared_skills,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
