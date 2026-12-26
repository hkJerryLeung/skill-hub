mod archive;
mod categorizer;
mod detached;
mod inventory;
mod library;
pub mod local_scout;
mod market;
mod preview;
mod scanner;
mod settings;
mod transfer;

use library::Library;
use local_scout::{LocalSkillModel, SkillScoutRequest, SkillScoutResponse};
use market::RemoteMarketEntry;
use scanner::{AgentTarget, SkillInfo};
use settings::{AppInfo, AppSettings, BrowserSessionState};
use tauri::{Manager, Runtime, State};

fn focus_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[tauri::command]
async fn scan_skills(library: State<'_, Library>) -> Result<Vec<SkillInfo>, String> {
    let roots = library.inventory.clone();
    // Automatic registration repair is a write, even during a scan.
    library
        .run(move || {
            let skills = scanner::scan_all_skills();
            roots.replace(skills.as_deref().unwrap_or_default());
            skills
        })
        .await
}

#[tauri::command]
async fn read_skill_preview(
    skill_path: String,
    relative_path: String,
    library: State<'_, Library>,
) -> Result<tauri::ipc::Response, String> {
    library
        .inventory
        .inspect(skill_path, move |skill, expected| {
            preview::read(skill, expected, relative_path.as_ref()).map(tauri::ipc::Response::new)
        })
        .await
}

#[tauri::command]
async fn read_skill_content(
    skill_path: String,
    library: State<'_, Library>,
) -> Result<String, String> {
    library
        .inventory
        .inspect(skill_path, preview::content)
        .await
}

#[tauri::command]
async fn list_skill_files(
    skill_path: String,
    library: State<'_, Library>,
) -> Result<Vec<String>, String> {
    library.inventory.inspect(skill_path, preview::files).await
}

#[tauri::command]
fn get_agent_targets() -> Vec<AgentTarget> {
    scanner::get_agent_paths()
}

#[tauri::command]
async fn fetch_remote_market(
    source: String,
    force_refresh: Option<bool>,
) -> Result<Vec<RemoteMarketEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        market::fetch_remote_market(&source, force_refresh.unwrap_or(false))
    })
    .await
    .map_err(|err| err.to_string())?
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
async fn save_app_settings(
    library: State<'_, Library>,
    settings_payload: AppSettings,
) -> Result<AppSettings, String> {
    library
        .run(move || settings::save_settings(&settings_payload))
        .await
}

#[tauri::command]
async fn reconcile_shared_library_targets(library: State<'_, Library>) -> Result<String, String> {
    library.run(scanner::reconcile_shared_library_targets).await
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
async fn install_skill(
    library: State<'_, Library>,
    source_path: String,
    target_agent: String,
) -> Result<String, String> {
    library
        .change(source_path, None, move |path| {
            scanner::install_skill(path, &target_agent)
        })
        .await
}

#[tauri::command]
async fn install_skill_to_shared_category(
    library: State<'_, Library>,
    source_path: String,
    category_slug: String,
) -> Result<String, String> {
    library
        .change(source_path, None, move |path| {
            scanner::install_skill_to_shared_category(path, &category_slug)
        })
        .await
}

#[tauri::command]
async fn install_skill_from_github(
    library: State<'_, Library>,
    github_url: String,
    target_agent: String,
    skill_name: Option<String>,
    market_source: Option<String>,
    market_url: Option<String>,
) -> Result<String, String> {
    library
        .run(move || {
            market::install_skill_from_github(
                &github_url,
                &target_agent,
                skill_name.as_deref(),
                market_source.as_deref(),
                market_url.as_deref(),
            )
        })
        .await
}

#[tauri::command]
async fn uninstall_skill(
    library: State<'_, Library>,
    skill_path: String,
) -> Result<String, String> {
    library
        .change(skill_path, Some("Bin"), |path| {
            let settings = settings::load_settings()?;
            if std::path::Path::new(path).parent() != Some(std::path::Path::new(&settings.bin_path))
            {
                return Err(
                    "The Bin location changed. Refresh the library before deleting.".into(),
                );
            }
            scanner::uninstall_skill(path)
        })
        .await
}

#[tauri::command]
async fn move_skill_to_bin(
    library: State<'_, Library>,
    skill_path: String,
) -> Result<String, String> {
    library
        .change(skill_path, None, scanner::move_skill_to_bin)
        .await
}

#[tauri::command]
async fn batch_migrate_skills(
    library: State<'_, Library>,
    skills: Vec<SkillInfo>,
    target_agent: String,
) -> Result<scanner::MigrationReport, String> {
    let inventory = library.inventory.clone();
    library
        .run(move || {
            scanner::batch_migrate_skills(skills, &target_agent, |row| {
                inventory.require(&row.path, Some(&row.agent))
            })
        })
        .await
}

#[tauri::command]
async fn move_shared_skill_to_category(
    library: State<'_, Library>,
    skill_path: String,
    category_slug: String,
) -> Result<String, String> {
    library
        .change(skill_path, Some("Shared Library"), move |path| {
            scanner::move_shared_skill_to_category(path, &category_slug)
        })
        .await
}

#[tauri::command]
async fn auto_categorize_shared_skills(
    library: State<'_, Library>,
    skill_paths: Vec<String>,
) -> Result<scanner::ClassificationReport, String> {
    let inventory = library.inventory.clone();
    library
        .run(move || {
            for path in &skill_paths {
                inventory.require(path, Some("Shared Library"))?;
            }
            scanner::auto_categorize_shared_skills(skill_paths)
        })
        .await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(Library::default())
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
