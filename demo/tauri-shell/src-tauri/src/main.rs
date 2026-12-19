// 在 Windows release 下不弹出额外控制台窗口（官方要求，勿删）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// 最简前后端命令通道：前端 invoke('greet', { name }) -> 后端返回字符串。
#[tauri::command]
fn greet(name: &str) -> String {
    format!("你好，{name}！这条消息来自 Tauri 后端 Rust。")
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![greet])
        .run(tauri::generate_context!())
        .expect("Tauri 应用启动失败");
}
