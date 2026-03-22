# CclearMax — C 盘释放工具

> 作者：SolarMax | 基于 Tauri 2 + Vue 3 + Rust 构建

一款专为 Windows 设计的 C 盘空间管理工具，通过 NTFS Junction Point 技术将目录"置换"到其他磁盘，在不影响任何程序正常运行的前提下释放 C 盘空间。

---

## 功能特性

- **目录置换**：将 C 盘目录移至 D 盘（或其他盘），原位创建 NTFS Junction Point，程序无感知
- **一键回滚**：随时将置换的目录迁回 C 盘，完全恢复原始状态
- **深度清理**：删除目录的同时清理关联注册表项
- **反取证粉碎**：对文件进行全量覆写（0x00），防止数据恢复
- **智能分析**：自动扫描推荐清理路径（临时文件、缓存等）
- **可视化磁盘**：Treemap 图形化展示磁盘占用，支持关键词搜索高亮

---

## 下载安装

前往 [Releases 页面](https://github.com/kaclea/CclearMax/releases) 下载最新版本：

| 文件 | 说明 |
|------|------|
| `CclearMax_v0.1.0_windows_x64.exe` | Windows 64 位可执行文件，直接运行 |

> **必须以管理员身份运行**，否则 NTFS Junction 操作会失败。
> 右键 exe → 「以管理员身份运行」

---

## 使用方法

### 一、目录置换（释放 C 盘空间）

1. 启动软件，左侧选择「目录视图」
2. 在路径框输入 `C:\` 点击「扫描」
3. 在 Treemap 中点击要置换的目录（如 `C:\tsetsrc`）
4. 右侧面板设置「置换目标盘」（如 `D:`）
5. 点击「**安全置换到 D: 盘**」

置换完成后：
- 目录真实数据已移至 `D:\目录名`
- `C:\目录名` 变为 Junction Point（占用极小，程序访问透明）
- C 盘空间立即释放

### 二、回滚置换

1. 扫描 D 盘，找到已置换的目录
2. 选中后点击「**移回 C 盘（回滚）**」
3. 数据迁回 C 盘，Junction Point 自动删除

### 三、深度清理

选中目录后点击「**连根拔起清理**」：
- 删除物理文件
- 清理相关注册表项
- 适用于卸载残留等场景

### 四、反取证粉碎

点击「**彻底覆写粉碎**」：
- 对文件内容进行 0x00 全量覆写
- 数据无法被恢复工具找回

### 五、智能分析

切换到「智能分析」标签：
- 自动扫描系统临时文件、各类缓存目录
- 显示可释放空间大小
- 支持批量清理

---

## 工作原理

```
置换前：C:\SomeApp\  ←── 真实文件，占用 C 盘空间

置换后：C:\SomeApp\  ←── NTFS Junction Point（空壳，几乎不占空间）
                              │
                              └──► D:\SomeApp\  ←── 真实文件
```

应用程序访问 `C:\SomeApp` 时，Windows 内核自动重定向到 `D:\SomeApp`，**全程透明，无需修改任何配置**。

---

## 注意事项

- 仅支持 **Windows 10 / 11**（需 NTFS 文件系统）
- 目标盘（如 D:）需有足够剩余空间
- 置换系统关键目录（`Windows`、`System32` 等）可能导致系统不稳定，请勿操作
- 粉碎操作**不可逆**，请谨慎使用
- 操作日志实时显示在底部面板，可随时查看状态

---

## 从源码构建

**环境要求：**
- [Node.js](https://nodejs.org/) 18+
- [Rust](https://rustup.rs/) 1.75+
- Windows SDK（用于 MSVC 工具链）

```bash
# 克隆仓库
git clone https://github.com/kaclea/CclearMax.git
cd CclearMax

# 安装前端依赖
npm install

# 开发模式
npm run tauri dev

# 构建 Release
npm run tauri build
```

构建产物位于 `src-tauri/target/release/cclear.exe`

---

## 技术栈

| 层 | 技术 |
|----|------|
| 前端 | Vue 3 + TypeScript + ECharts |
| 后端 | Rust + Tauri 2 |
| 打包 | Tauri Bundle (NSIS) |
| 系统 | NTFS Junction、Windows Registry、robocopy |

---

## License

MIT
