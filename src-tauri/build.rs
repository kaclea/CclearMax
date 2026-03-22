fn main() {
    // ── Windows UAC 提升：requireAdministrator ─────────────────────────────
    // 使用 MSVC 链接器内置的 /MANIFESTUAC 标志，直接写入 PE 清单中的
    // requestedExecutionLevel，不生成任何额外资源文件，
    // 因此不会与 tauri-build 的 VERSION 资源冲突（避免 CVT1100/LNK1123）。
    #[cfg(target_os = "windows")]
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
    );

    // Tauri 构建脚本（生成 tauri::generate_context! 所需元数据）
    tauri_build::build()
}
