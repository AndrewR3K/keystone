fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new().app_manifest(
            tauri_build::AppManifest::new().commands(&[
                "browser_open",
                "browser_bounds",
                "browser_action",
                "browser_close",
                "browser_hide_all",
                "browser_eval",
                "browser_screenshot",
                "browser_console",
                "browser_network",
                "browser_input",
                "browser_upload",
                "browser_emulate",
                "browser_dialog",
                "browser_nav_status",
                "app_hide_to_tray",
                "app_quit",
            ]),
        ),
    )
    .expect("failed to run tauri-build");
}
