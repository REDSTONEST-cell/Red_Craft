//! Tauri 外壳：把 launcher-core 包装成 commands 与 events。

mod auth;
mod account_profile;
#[cfg(target_os = "android")]
mod android_game;
mod background;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod mobile_runtime;
mod commands;
mod content;
mod error;
mod launch;
mod logger;
mod memory;
mod migrate;
mod lan;
mod multiplayer;
mod resources;
mod secrets;
mod settings;
mod state;
mod tasks;
mod updater;
mod ygg;
mod zh_names;

use state::AppState;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 以管理员身份运行的内存优化助手：只做优化然后退出
    if memory::run_helper_if_requested() {
        return;
    }
    if updater::redirect_legacy_install() {
        return;
    }
    let state = AppState::load();
    logger::init(&state.paths.config_dir);
    log::info!(
        "RCL {} 启动，游戏目录 {}，便携模式 {}",
        launcher_core::LAUNCHER_VERSION,
        state.game_dir().root().display(),
        state.paths.portable
    );
    tauri::Builder::default()
        .on_window_event(|window, _| {
            background::window_changed(window.app_handle());
            memory::webview_memory_follow_window(window);
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .register_asynchronous_uri_scheme_protocol("rcicon", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            tauri::async_runtime::spawn(async move {
                responder.respond(content::serve_icon(app, request).await);
            });
        })
        // 网页壁纸：只提供壁纸库中网页壁纸项目目录内的文件，见 background::web
        .register_asynchronous_uri_scheme_protocol("rcwall", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(background::serve_web(&app, &request));
            });
        })
        .setup(|app| {
            updater::cleanup(&app.state::<AppState>());
            #[cfg(target_os = "android")]
            android_game::register_java_runner(app.handle().clone());
            // Mod 中文名数据库（约 3MB 内存）不在启动时加载，第一次搜索资源时再加载（约 25ms）
            // 保险：前端若因异常没有通知就绪，2 秒后仍然显示窗口
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                if let Some(w) = tauri::Manager::get_webview_window(&handle, "main") {
                    if !w.is_visible().unwrap_or(true) {
                        let _ = w.show();
                    }
                }
            });
            // 后台补全离线账号的同名正版皮肤（添加账号时可能因网络问题没有查到）
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                commands::refresh_missing_skins(&handle).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            account_profile::account_profile,
            account_profile::account_upload_skin,
            account_profile::account_set_cape,
            account_profile::account_save_skin,
            content::content_translations,
            background::background_list,
            background::background_resolve,
            background::background_thumbnail,
            background::background_apply,
            background::background_import,
            background::background_crop,
            background::background_scan,
            background::background_remove,
            background::background_scene_mode,
            background::background_window_state,
            commands::app_info,
            commands::app_ready,
            commands::get_settings,
            commands::save_settings,
            commands::version_list,
            commands::list_instances,
            commands::loader_versions,
            commands::optifine_versions,
            content::shader_mod_for,
            commands::install_instance,
            commands::repair_instance,
            commands::delete_instance,
            commands::rename_instance,
            commands::set_instance_icon,
            commands::get_instance_config,
            commands::save_instance_config,
            commands::set_instance_favorite,
            commands::select_instance,
            commands::open_instance_dir,
            commands::open_game_dir,
            commands::open_file,
            commands::read_game_file,
            commands::list_accounts,
            commands::add_offline_account,
            commands::remove_account,
            commands::refresh_offline_skin,
            commands::select_account,
            commands::scan_java,
            commands::probe_java,
            commands::cancel_task,
            auth::ms_login_start,
            auth::ms_login_finish,
            auth::ms_login_cancel,
            auth::ms_browser_start,
            auth::ms_browser_finish,
            auth::ms_refresh_account,
            migrate::import_locations,
            migrate::import_scan,
            migrate::import_instances,
            migrate::import_accounts,
            ygg::ygg_resolve,
            ygg::ygg_login,
            ygg::ygg_select,
            ygg::ygg_cancel,
            ygg::ygg_refresh_account,
            content::content_search,
            content::content_instance,
            content::content_versions,
            content::content_project,
            content::content_plan,
            content::content_install,
            content::read_modpack_file,
            content::install_modpack,
            content::export_entries,
            content::export_modpack,
            memory::memory_status,
            memory::optimize_memory,
            memory::trim_webview_memory,
            updater::check_update,
            updater::download_update,
            updater::apply_update,
            content::mods_list,
            content::mod_set_enabled,
            content::mod_delete,
            content::mods_check_updates,
            content::mods_update,
            resources::files_list,
            resources::file_set_active,
            resources::files_import,
            resources::save_export_zip,
            resources::files_delete,
            launch::launch_instance,
            launch::kill_game,
            multiplayer::multiplayer_info,
            multiplayer::multiplayer_state,
            multiplayer::multiplayer_host,
            multiplayer::multiplayer_join,
            multiplayer::multiplayer_leave,
            multiplayer::multiplayer_install,
            multiplayer::multiplayer_diagnose,
            multiplayer::multiplayer_link,
            multiplayer::multiplayer_export_log,
        ])
        .build(tauri::generate_context!())
        .expect("启动 RCL 失败")
        .run(|_, event| {
            // 退出时关闭联机组件（房间随之关闭）
            if let tauri::RunEvent::Exit = event {
                multiplayer::shutdown();
            }
        });
}
