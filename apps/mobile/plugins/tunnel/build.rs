// SPDX-License-Identifier: GPL-3.0-or-later

const COMMANDS: &[&str] = &[
    "prepare",
    "start",
    "stop",
    "reload",
    "status",
    "shared_dir",
    "memory",
    "list_apps",
    "device_status",
    "request_battery_exemption",
    "copy_text",
    "save_text_document",
    "open_network_settings",
    "open_vpn_settings",
    "open_https_url",
    "open_project_page",
    "install_apk",
];

fn main() {
    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .build();
}
