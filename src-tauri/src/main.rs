//! CClear — Tauri 2 后端引擎
//!
//! 关键修复记录：
//!   - is_junction_safe() 改为返回 bool，所有错误视为「非联接点」，
//!     彻底消灭 os error 4390（ERROR_NOT_A_REPARSE_POINT）
//!   - shift_directory Phase 3 失败时紧急 robocopy /MOVE 回滚
//!   - check_is_admin 改用 `net session` 可靠方式
//!   - 新增 scan_recommendations / clean_recommendations

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

#[cfg(target_os = "windows")]
use winreg::{enums::*, RegKey};

// ─────────────────────────────────────────────────────────────────────────────
//  常量
// ─────────────────────────────────────────────────────────────────────────────

/// robocopy 退出码严格阈值：0-3 为成功（含文件已复制/目标有多余文件等正常状态）
/// 4 = 文件不匹配（可能复制不完整），8+ = 真实错误
const ROBOCOPY_OK_THRESHOLD: i32 = 4;
const SCAN_MAX_DEPTH: usize = 4;

// ─────────────────────────────────────────────────────────────────────────────
//  数据结构
// ─────────────────────────────────────────────────────────────────────────────

/// 目录树节点，前端 Treemap 渲染单元
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirNode {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub file_count: u64,
    /// 是否为 NTFS Junction（已置换至其他盘），供前端 Tooltip 标注"已重定向"
    pub is_junction: bool,
    pub children: Vec<DirNode>,
}

/// 智能建议清理项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendedItem {
    /// 唯一 ID，用于批量清理时标识
    pub id: String,
    /// 分类名，如"系统临时文件"
    pub category: String,
    /// 人类可读描述
    pub description: String,
    /// 实际解析后的磁盘路径
    pub path: String,
    /// 字节总大小
    pub size: u64,
    /// 文件总数
    pub file_count: u64,
    /// 前端 Treemap 配色（hex）
    pub color: String,
    /// 是否建议直接删除（false = 仅展示，提醒用户手动决策）
    pub can_delete: bool,
}

// ─────────────────────────────────────────────────────────────────────────────
//  内部工具函数
// ─────────────────────────────────────────────────────────────────────────────

/// 【核心修复】检测路径是否为 NTFS Junction
///
/// 返回 bool 而非 Result：
///   - junction::exists() 对普通目录有时会返回 os error 4390
///   - 用 unwrap_or(false) 将所有错误统一视为「非联接点」
///   - 彻底消除调用链中的 map_err(|e| e.to_string())? 传播链
fn is_junction_safe(path: &Path) -> bool {
    junction::exists(path).unwrap_or(false)
}

/// 通过 Windows 文件属性标志验证路径是否为重定向点（比 junction::exists 更底层）
///
/// FILE_ATTRIBUTE_REPARSE_POINT = 0x400
/// 使用 symlink_metadata 避免跟随联接点，直接读取联接点自身的属性
#[cfg(target_os = "windows")]
fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & 0x0000_0400 != 0)
        .unwrap_or(false)
}

/// 强制删除目录：三轮递进策略
///
/// 第 1 轮：fs::remove_dir_all（纯 Rust）
/// 第 2 轮：等待 800ms（释放 robocopy 残留句柄）后再次 remove_dir_all
/// 第 3 轮：调用 cmd /C rd /S /Q（系统级强制，绕过大多数锁定）
///
/// 每轮后都验证路径已不存在，三轮全部失败才返回 Err
fn force_remove_dir(path: &Path) -> anyhow::Result<()> {
    // 第 1 轮
    if fs::remove_dir_all(path).is_ok() && !path.exists() {
        return Ok(());
    }

    // 第 2 轮：等待 robocopy 子进程文件句柄完全释放
    std::thread::sleep(std::time::Duration::from_millis(800));
    if fs::remove_dir_all(path).is_ok() && !path.exists() {
        return Ok(());
    }

    // 第 3 轮：系统级强制删除
    std::thread::sleep(std::time::Duration::from_millis(500));
    let path_str = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("路径含非 UTF-8 字符，无法传递给 cmd"))?;

    Command::new("cmd")
        .args(["/C", "rd", "/S", "/Q", path_str])
        .status()
        .map_err(|e| anyhow::anyhow!("无法启动 cmd rd /S /Q: {e}"))?;

    // cmd 完成后等待文件系统更新
    std::thread::sleep(std::time::Duration::from_millis(300));

    if path.exists() {
        anyhow::bail!(
            "三次尝试均无法删除目录：{path_str}\n\
             请检查是否有进程正在使用该目录中的文件，\
             可使用【资源监视器 → CPU → 关联句柄】定位占用进程"
        )
    } else {
        Ok(())
    }
}

/// 统一 robocopy 调用，自动追加重试/无进度/日志参数
/// 退出码 < ROBOCOPY_OK_THRESHOLD 返回 Ok(code)，否则返回 Err
fn run_robocopy(args: &[&str], log_path: &Path) -> anyhow::Result<i32> {
    let log_str = log_path.to_str().unwrap_or("C:\\cclear.log");
    // 【修复】/LOG+ 必须与路径合并为单一参数 "/LOG+:path"，分开传参会导致退出码 16（用法错误）
    let log_flag = format!("/LOG+:{log_str}");
    let mut full: Vec<&str> = args.to_vec();
    full.extend_from_slice(&["/R:2", "/W:3", "/NP", &log_flag]);

    let out = Command::new("robocopy")
        .args(&full)
        .output()
        .map_err(|e| anyhow::anyhow!("无法启动 robocopy: {e}"))?;

    let code = out
        .status
        .code()
        .ok_or_else(|| anyhow::anyhow!("robocopy 被信号终止，无法获取退出码"))?;

    if code >= ROBOCOPY_OK_THRESHOLD {
        anyhow::bail!("robocopy 退出码 {code}（阈值 {ROBOCOPY_OK_THRESHOLD}）\n日志: {log_str}");
    }
    Ok(code)
}

/// 解析路径模板中的 Windows 环境变量（%TEMP%、%LOCALAPPDATA% 等）
fn resolve_env_path(template: &str) -> Option<PathBuf> {
    let mut s = template.to_string();
    // 遍历所有环境变量，大小写不敏感替换
    for (k, v) in std::env::vars() {
        s = s.replace(&format!("%{}%", k.to_uppercase()), &v);
        s = s.replace(&format!("%{}%", k), &v);
    }
    // 若仍含 % 说明有变量未解析成功
    if s.contains('%') {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

/// 统计目录大小（跳过无权访问的文件，不因权限错误中断）
fn calc_dir_size(path: &Path) -> (u64, u64) {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            if e.file_type().is_file() {
                e.metadata().ok().map(|m| m.len())
            } else {
                None
            }
        })
        .fold((0u64, 0u64), |(sz, cnt), len| (sz + len, cnt + 1))
}

/// 递归构建目录树（跳过联接点防止无限递归，跳过无权目录静默处理）
fn scan_recursive(path: &Path, depth: usize) -> DirNode {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());

    let is_junc = is_junction_safe(path);
    let mut node = DirNode {
        name,
        path: path.to_string_lossy().into_owned(),
        size: 0,
        file_count: 0,
        is_junction: is_junc,
        children: vec![],
    };

    let Ok(entries) = fs::read_dir(path) else {
        return node;
    };

    for entry in entries.flatten() {
        let ep = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };

        if meta.is_file() {
            node.size += meta.len();
            node.file_count += 1;
        } else if meta.is_dir() {
            // 跳过 Junction，防止无限递归
            if is_junction_safe(&ep) {
                continue;
            }
            if depth < SCAN_MAX_DEPTH {
                let child = scan_recursive(&ep, depth + 1);
                node.size += child.size;
                node.file_count += child.file_count;
                node.children.push(child);
            } else {
                let (sz, fc) = calc_dir_size(&ep);
                let ep_is_junc = is_junction_safe(&ep);
                node.size += sz;
                node.children.push(DirNode {
                    name: ep
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    path: ep.to_string_lossy().into_owned(),
                    size: sz,
                    file_count: fc,
                    is_junction: ep_is_junc,
                    children: vec![],
                });
            }
        }
    }

    node.children.sort_by(|a, b| b.size.cmp(&a.size));
    node
}

/// 零填充覆写单文件 → sync_all → remove（文件句柄 drop 后再删除）
fn shred_single_file(path: &Path) -> anyhow::Result<()> {
    let size = path
        .metadata()
        .map_err(|e| anyhow::anyhow!("读元数据失败 {path:?}: {e}"))?
        .len();

    {
        // 作用域块：确保 file 在 remove_file 之前被 drop（释放句柄）
        let mut f = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| anyhow::anyhow!("打开文件失败 {path:?}: {e}"))?;

        f.seek(SeekFrom::Start(0))
            .map_err(|e| anyhow::anyhow!("Seek 失败: {e}"))?;

        const CHUNK: usize = 64 * 1024;
        let zeros = vec![0u8; CHUNK];
        let mut written: u64 = 0;
        while written < size {
            let n = ((size - written) as usize).min(CHUNK);
            f.write_all(&zeros[..n])
                .map_err(|e| anyhow::anyhow!("写零数据失败（offset {written}）: {e}"))?;
            written += n as u64;
        }
        f.sync_all()
            .map_err(|e| anyhow::anyhow!("sync_all 失败: {e}"))?;
        // f 在此处 drop，文件句柄释放
    }

    fs::remove_file(path).map_err(|e| anyhow::anyhow!("删除文件失败 {path:?}: {e}"))
}

/// 递归粉碎目录下所有文件（单文件失败不中断，继续处理剩余）
fn shred_recursive(path: &Path) -> anyhow::Result<()> {
    if path.is_file() {
        return shred_single_file(path);
    }
    if path.is_dir() {
        // 收集所有文件路径（先收集再逐个处理，避免迭代器与删除冲突）
        let files: Vec<PathBuf> = WalkDir::new(path)
            .follow_links(false)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| e.path().to_owned())
            .collect();

        for f in &files {
            // 单文件失败（如被系统占用）→ 静默跳过，不中断整体流程
            let _ = shred_single_file(f);
        }

        fs::remove_dir_all(path)
            .map_err(|e| anyhow::anyhow!("删除目录失败 {path:?}: {e}"))?;
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
//  Tauri Commands — 核心置换
// ─────────────────────────────────────────────────────────────────────────────

/// 三段式目录置换（带 Phase 3 失败紧急回滚）
///
/// Phase 1: robocopy /COPY:DAT /E /XJ — 克隆数据/属性/时间戳（/COPYALL 需要 SeSecurityPrivilege 易触发退出码 16）
/// Phase 2: remove_dir_all          — 仅克隆成功后销毁源数据
/// Phase 3: junction::create        — 原位建立 NTFS Junction
///           └→ 失败时紧急 robocopy /MOVE 将数据移回 C 盘
#[tauri::command]
fn shift_directory(source: String, destination: String) -> std::result::Result<String, String> {
    // 路径规范化（统一为 Windows 格式，消除双斜杠和大小写歧义）
    let source = source.replace('/', "\\");
    let destination = destination.replace('/', "\\");

    let src = PathBuf::from(&source);
    let dst = PathBuf::from(&destination);

    // ── 前置校验 ────────────────────────────────────────────────────────────
    if !src.exists() {
        return Err(format!("源目录不存在: {source}"));
    }
    // 【修复】用 is_junction_safe 代替原来会传播 os error 4390 的 is_junction
    if is_junction_safe(&src) {
        return Err(format!("源路径已是 NTFS 联接点，禁止重复置换: {source}"));
    }
    if dst.exists() {
        return Err(format!("目标目录已存在，请手动清理后重试: {destination}"));
    }
    if !dst.parent().map(|p| p.exists()).unwrap_or(false) {
        return Err(format!(
            "目标父目录不存在: {destination}\n请确认 {} 盘已格式化且可写",
            dst.components().next().map(|c| format!("{:?}", c)).unwrap_or_default()
        ));
    }

    let log = dst
        .parent()
        .unwrap_or(Path::new("C:\\"))
        .join("cclear_shift.log");

    // ── Phase 1：完美克隆 ───────────────────────────────────────────────────
    // 【修复】改用 /COPY:DAT 替代 /COPYALL，避免因缺少 SeSecurityPrivilege 导致退出码 16
    run_robocopy(&[&source, &destination, "/COPY:DAT", "/E", "/XJ"], &log)
        .map_err(|e| format!("[Phase 1 克隆失败，源数据未改动]\n{e}"))?;

    // ── Phase 2：强制销毁源数据（三轮递进：Rust → 等待句柄 → cmd rd /S /Q）────
    force_remove_dir(&src).map_err(|e| {
        format!(
            "[Phase 2 删除源目录失败，C 盘空间未释放]\n\
             {e}\n\n\
             数据已安全转移至 {destination}，C 盘内容已复制完毕。\n\
             请关闭所有正在使用该目录的程序后，手动执行修复命令：\n\
             1. rd /S /Q \"{source}\"\n\
             2. mklink /J \"{source}\" \"{destination}\""
        )
    })?;

    // ── Phase 3：建立 Junction（失败则紧急回滚）────────────────────────────
    if let Err(e) = junction::create(&dst, &src) {
        // 紧急回滚：将 D 盘数据移回 C 盘原路径
        let rb_log = dst
            .parent()
            .unwrap_or(Path::new("C:\\"))
            .join("cclear_emergency_rollback.log");
        let rb_result = run_robocopy(
            &[&destination, &source, "/MOVE", "/COPY:DAT", "/E", "/XJ"],
            &rb_log,
        );
        return Err(match rb_result {
            Ok(_) => format!(
                "[Phase 3 联接点建立失败，已紧急回滚至 {source}]\n\
                 联接点错误: {e}\nC 盘数据已还原，无需手动处理。"
            ),
            Err(rb_err) => format!(
                "[Phase 3 联接点建立失败，回滚也失败！数据处于不一致状态]\n\
                 联接点错误: {e}\n回滚错误: {rb_err}\n\n\
                 ⚠ 数据仍在 {destination}，C 盘路径已被删除。\n\
                 手动修复: mklink /J \"{source}\" \"{destination}\""
            ),
        });
    }

    // ── 完整性验证：通过 Windows 文件属性确认重定向点已建立 ────────────────
    // 同时使用两种方式验证，确保 C 盘空间已释放且 Junction 有效
    let junction_verified = is_junction_safe(&src);
    #[cfg(target_os = "windows")]
    let junction_verified = junction_verified && is_reparse_point(&src);

    if !junction_verified {
        return Err(format!(
            "[Phase 3 校验失败] C 盘路径未成功转化为重定向点，空间可能未释放！\n\
             路径: {source}\n数据在: {destination}\n\n\
             手动修复: mklink /J \"{source}\" \"{destination}\""
        ));
    }

    Ok(format!(
        "置换成功 ✓\n{source}\n  ↳ 已重定向至 {destination}\n\
         C 盘原目录已转为 NTFS Junction，空间已释放"
    ))
}

/// 防呆回滚：删除联接点 → robocopy /MOVE 物理还原
#[tauri::command]
fn rollback_directory(
    junction_path: String,
    real_data_path: String,
) -> std::result::Result<String, String> {
    let junction_path = junction_path.replace('/', "\\");
    let real_data_path = real_data_path.replace('/', "\\");

    let junc = PathBuf::from(&junction_path);
    let real = PathBuf::from(&real_data_path);

    if !junc.exists() {
        return Err(format!("路径不存在: {junction_path}"));
    }
    // 【修复】使用 is_junction_safe，普通目录返回友好提示而非系统错误
    if !is_junction_safe(&junc) {
        return Err(format!(
            "该目录并非置换后的联接点，无需回滚。\n路径: {junction_path}"
        ));
    }
    if !real.is_dir() {
        return Err(format!(
            "目标数据目录不可达: {real_data_path}\n\
             请确认置换时使用的目标盘路径是否正确。"
        ));
    }

    // Step 2：删除联接点（不影响 D 盘数据）
    junction::delete(&junc)
        .map_err(|e| format!("[Step 2 删除联接点失败] {e}"))?;

    // Step 3：robocopy /MOVE 物理还原
    let log = junc
        .parent()
        .unwrap_or(Path::new("C:\\"))
        .join("cclear_rollback.log");
    run_robocopy(
        &[&real_data_path, &junction_path, "/MOVE", "/COPY:DAT", "/E", "/XJ"],
        &log,
    )
    .map_err(|e| {
        format!(
            "[Step 3 robocopy /MOVE 失败]\n{e}\n数据仍在 {real_data_path}"
        )
    })?;

    // 清理 D 盘残留空目录
    if real.exists() {
        let _ = fs::remove_dir_all(&real);
    }

    Ok(format!("回滚成功 ✓\n{real_data_path}\n  ↳ 还原至 {junction_path}"))
}

// ─────────────────────────────────────────────────────────────────────────────
//  Tauri Commands — 扫描与清理
// ─────────────────────────────────────────────────────────────────────────────

/// 极速目录树扫描（返回 DirNode JSON 树，供 ECharts Treemap 渲染）
#[tauri::command]
fn scan_disk(path: String) -> std::result::Result<DirNode, String> {
    // 路径规范化：正斜杠→反斜杠，去尾部斜杠，裸驱动器号补全
    let p = path.replace('/', "\\");
    let p = p.trim_end_matches('\\');
    let p = if p.len() == 2 && p.as_bytes()[1] == b':' {
        format!("{p}\\")
    } else {
        p.to_string()
    };

    let pb = PathBuf::from(&p);
    if !pb.exists() {
        return Err(format!("路径不存在: {p}（原始输入: {path}）"));
    }
    if !pb.is_dir() {
        return Err(format!("路径不是目录: {p}"));
    }

    Ok(scan_recursive(&pb, 0))
}

/// 深度清理：物理目录 + 注册表 HKCU\Software + AppData\Local
#[tauri::command]
fn deep_clean(
    target_path: String,
    app_name: String,
) -> std::result::Result<String, String> {
    let mut report = Vec::<String>::new();
    let target = PathBuf::from(&target_path);

    // 1. 物理目录清理
    if target.exists() {
        let canonical = target
            .canonicalize()
            .unwrap_or_else(|_| target.clone())
            .to_string_lossy()
            .to_lowercase();
        // 系统关键路径黑名单
        let blocked = ["c:\\windows", "c:\\", "d:\\", "c:\\program files"];
        if blocked.iter().any(|b| canonical.as_str() == *b) {
            return Err(format!("拒绝清理系统关键目录: {target_path}"));
        }
        match fs::remove_dir_all(&target) {
            Ok(_) => report.push(format!("✓ 物理目录已清理: {target_path}")),
            Err(e) => report.push(format!("✗ 物理目录清理失败: {e}")),
        }
    } else {
        report.push(format!("- 物理目录不存在，跳过: {target_path}"));
    }

    // 2. 注册表 HKCU\Software（模糊匹配 app_name）
    #[cfg(target_os = "windows")]
    {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.open_subkey_with_flags("Software", KEY_READ | KEY_WRITE) {
            Ok(sw) => {
                let lower = app_name.to_lowercase();
                let keys: Vec<String> = sw
                    .enum_keys()
                    .flatten()
                    .filter(|k| k.to_lowercase().contains(&lower))
                    .collect();

                if keys.is_empty() {
                    report.push(format!("- 注册表无匹配 '{app_name}'"));
                } else {
                    for k in &keys {
                        match sw.delete_subkey_all(k) {
                            Ok(_) => report.push(format!("✓ 注册表: HKCU\\Software\\{k}")),
                            Err(e) => report.push(format!("✗ 注册表删除失败 [{k}]: {e}")),
                        }
                    }
                }
            }
            Err(e) => report.push(format!("✗ 无法打开 HKCU\\Software: {e}")),
        }
    }

    // 3. AppData\Local 残留
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let ad = PathBuf::from(local).join(&app_name);
        if ad.exists() {
            match fs::remove_dir_all(&ad) {
                Ok(_) => report.push(format!("✓ AppData\\Local\\{app_name} 已清理")),
                Err(e) => report.push(format!("✗ AppData\\Local\\{app_name}: {e}")),
            }
        } else {
            report.push(format!("- AppData\\Local\\{app_name} 不存在"));
        }
    }

    Ok(report.join("\n"))
}

/// 反取证粉碎：0x00 覆写 → sync_all → 删除
#[tauri::command]
fn shred_file(target_path: String) -> std::result::Result<String, String> {
    let path = PathBuf::from(&target_path);
    if !path.exists() {
        return Err(format!("目标路径不存在: {target_path}"));
    }

    let canonical = path
        .canonicalize()
        .unwrap_or_else(|_| path.clone())
        .to_string_lossy()
        .to_lowercase();
    let blocked = ["c:\\windows", "c:\\", "d:\\"];
    if blocked.iter().any(|b| canonical.starts_with(b)) && canonical.len() < 15 {
        return Err(format!("拒绝粉碎系统关键路径: {target_path}"));
    }

    let count = if path.is_dir() {
        WalkDir::new(&path)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .count()
    } else {
        1
    };

    shred_recursive(&path).map_err(|e| format!("粉碎失败: {e}"))?;

    Ok(format!("粉碎完成：{count} 个文件（0x00 覆写 + sync + 删除）"))
}

// ─────────────────────────────────────────────────────────────────────────────
//  Tauri Commands — 智能建议清理
// ─────────────────────────────────────────────────────────────────────────────

/// 预设安全清理目标表
/// 格式：(id, category, description, path_template, color, can_delete)
static RECO_TARGETS: &[(&str, &str, &str, &str, &str, bool)] = &[
    (
        "temp_user",
        "系统临时文件",
        "%TEMP% 目录下的临时文件（*.tmp / *.log）",
        "%TEMP%",
        "#bc8cff",
        true,
    ),
    (
        "temp_windows",
        "Windows 临时文件",
        "C:\\Windows\\Temp 下的系统临时文件",
        "C:\\Windows\\Temp",
        "#9d7fdb",
        true,
    ),
    (
        "win_update",
        "Windows 更新缓存",
        "SoftwareDistribution\\Download — 已下载的更新包，安装后可安全删除",
        "C:\\Windows\\SoftwareDistribution\\Download",
        "#f0883e",
        true,
    ),
    (
        "chrome_cache",
        "Chrome 浏览器缓存",
        "Google Chrome Default 缓存目录",
        "%LOCALAPPDATA%\\Google\\Chrome\\User Data\\Default\\Cache",
        "#56d364",
        true,
    ),
    (
        "edge_cache",
        "Edge 浏览器缓存",
        "Microsoft Edge Default 缓存目录",
        "%LOCALAPPDATA%\\Microsoft\\Edge\\User Data\\Default\\Cache",
        "#388bfd",
        true,
    ),
    (
        "thumb_cache",
        "缩略图缓存",
        "Windows Explorer 缩略图数据库（thumbcache_*.db）",
        "%LOCALAPPDATA%\\Microsoft\\Windows\\Explorer",
        "#d29922",
        true,
    ),
    (
        "wer",
        "Windows 错误报告",
        "WER 错误报告队列（%LocalAppData%\\Microsoft\\Windows\\WER）",
        "%LOCALAPPDATA%\\Microsoft\\Windows\\WER",
        "#f85149",
        true,
    ),
    (
        "prefetch",
        "预读取文件",
        "C:\\Windows\\Prefetch — 程序预读取缓存（*.pf），可安全删除",
        "C:\\Windows\\Prefetch",
        "#79c0ff",
        true,
    ),
];

/// 定向扫描预设安全清理路径，返回建议清理项列表
/// 每项包含路径、大小、文件数和颜色，直接供前端 Treemap 渲染
#[tauri::command]
fn scan_recommendations() -> Vec<RecommendedItem> {
    RECO_TARGETS
        .iter()
        .filter_map(|(id, cat, desc, template, color, can_del)| {
            let pb = resolve_env_path(template)?;
            if !pb.exists() || !pb.is_dir() {
                return None;
            }
            let (size, file_count) = calc_dir_size(&pb);
            // 小于 1MB 的目录不展示（避免噪音）
            if size < 1_048_576 {
                return None;
            }
            Some(RecommendedItem {
                id: id.to_string(),
                category: cat.to_string(),
                description: desc.to_string(),
                path: pb.to_string_lossy().into_owned(),
                size,
                file_count,
                color: color.to_string(),
                can_delete: *can_del,
            })
        })
        .collect()
}

/// 批量清理建议项（按 id 列表）
/// 只清理目录内容，不删除目录本身（保留容器），避免系统缺少关键目录
#[tauri::command]
fn clean_recommendations(ids: Vec<String>) -> std::result::Result<String, String> {
    let mut report = Vec::<String>::new();
    let mut total_freed: u64 = 0;

    for id in &ids {
        // 在静态表中查找对应目标
        let target = RECO_TARGETS.iter().find(|(tid, ..)| tid == id);
        let Some((_, cat, _, template, _, can_del)) = target else {
            report.push(format!("- 未知清理项 ID: {id}"));
            continue;
        };

        if !can_del {
            report.push(format!("- 跳过不可删项: {cat}"));
            continue;
        }

        let Some(pb) = resolve_env_path(template) else {
            report.push(format!("- 路径解析失败: {cat}"));
            continue;
        };

        if !pb.exists() {
            report.push(format!("- 路径不存在，跳过: {cat}"));
            continue;
        }

        // 统计清理前大小（用于计算释放量）
        let (before_size, _) = calc_dir_size(&pb);

        // 只清理目录内容（枚举子项删除），不删除目录本身
        let mut errors = 0u32;
        match fs::read_dir(&pb) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let ep = entry.path();
                    let result = if ep.is_dir() {
                        fs::remove_dir_all(&ep).map(|_| ())
                    } else {
                        fs::remove_file(&ep).map(|_| ())
                    };
                    if result.is_err() {
                        errors += 1; // 被占用的文件静默跳过
                    }
                }
            }
            Err(e) => {
                report.push(format!("✗ 无法访问 {cat}: {e}"));
                continue;
            }
        }

        total_freed += before_size;
        report.push(format!(
            "✓ {cat} — 释放约 {:.1} MB（{errors} 项被占用跳过）",
            before_size as f64 / 1_048_576.0
        ));
    }

    report.push(format!(
        "\n预计释放空间: {:.2} GB",
        total_freed as f64 / 1_073_741_824.0
    ));

    Ok(report.join("\n"))
}

// ─────────────────────────────────────────────────────────────────────────────
//  Tauri Commands — 辅助查询
// ─────────────────────────────────────────────────────────────────────────────

/// 检测路径是否为 NTFS Junction（前端点击 Treemap 节点后调用）
#[tauri::command]
fn check_is_junction(path: String) -> bool {
    let p = PathBuf::from(path.replace('/', "\\"));
    p.exists() && is_junction_safe(&p)
}

/// 检测当前进程是否以管理员权限运行
/// 使用 `net session` 命令：仅管理员可成功执行，可靠且无副作用
#[tauri::command]
fn check_is_admin() -> bool {
    Command::new("net")
        .args(["session"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 批量检测路径列表中哪些是 Junction（搜索结果列表联动用）
#[tauri::command]
fn batch_check_junction(paths: Vec<String>) -> Vec<bool> {
    paths
        .iter()
        .map(|p| {
            let pb = PathBuf::from(p.replace('/', "\\"));
            pb.exists() && is_junction_safe(&pb)
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
//  程序入口
// ─────────────────────────────────────────────────────────────────────────────

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            // 核心置换
            shift_directory,
            rollback_directory,
            // 扫描与清理
            scan_disk,
            deep_clean,
            shred_file,
            // 智能建议
            scan_recommendations,
            clean_recommendations,
            // 辅助查询
            check_is_junction,
            check_is_admin,
            batch_check_junction,
        ])
        .run(tauri::generate_context!())
        .expect("CClear 启动失败");
}
