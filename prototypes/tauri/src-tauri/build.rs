fn main() {
    // Declaring the commands makes Tauri generate a permission for each. Without this, any page in
    // any window could call all of them.
    let commands = tauri_build::AppManifest::new().commands(&[
        "connect",
        "sync",
        "save",
        "overwrite",
        "reload",
        "set_edited",
        "ask_about_changes",
        "close",
        "selftest_start",
        "selftest_progress",
        "selftest_front",
        "selftest_input",
        "selftest_switch",
        "selftest_disk",
        "selftest_write_outside",
        "selftest_caret",
        "selftest_snapshot",
        "selftest_probe",
        "selftest_finish",
    ]);
    let attributes = tauri_build::Attributes::new()
        .app_manifest(commands)
        .capabilities_path_pattern("./capabilities/editor.json");
    tauri_build::try_build(attributes).expect("tauri-build failed");
}
