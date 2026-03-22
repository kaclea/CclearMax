<script setup lang="ts">
/**
 * CClear — 主界面 v3
 *
 * 新增：
 *   - 左栏 Tab：目录视图 / 智能分析（切换 Treemap ↔ 建议清理列表）
 *   - 搜索关键字匹配节点高亮（匹配节点显示金色边框）
 *   - 批量清理二次确认弹窗（逐项列出 + 预计释放空间）
 *   - check_is_admin 改用 net session，结果准确
 */
import { ref, computed, watch, onMounted, onUnmounted, nextTick } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import * as echarts from "echarts";

// ─────────────────────────────────────────────────────────────────────────────
//  类型定义
// ─────────────────────────────────────────────────────────────────────────────

interface DirNode {
  name: string; path: string; size: number; file_count: number;
  is_junction: boolean; children: DirNode[];
}

interface SelectedInfo {
  name: string; path: string; size: number; file_count: number; isJunction: boolean;
}

interface RecommendedItem {
  id: string; category: string; description: string;
  path: string; size: number; file_count: number;
  color: string; can_delete: boolean;
}

interface LogEntry {
  time: string; level: "info" | "success" | "error" | "warn"; msg: string;
}

// ─────────────────────────────────────────────────────────────────────────────
//  响应式状态
// ─────────────────────────────────────────────────────────────────────────────

const mode          = ref<"tree" | "reco">("tree");
const scanPath      = ref("C:\\");
const destDrive     = ref("D:");
const searchKw      = ref("");
const scanning      = ref(false);
const recoScanning  = ref(false);
const operating     = ref(false);
const isAdmin       = ref<boolean | null>(null);
const treeRoot      = ref<DirNode | null>(null);
const recoItems     = ref<RecommendedItem[]>([]);
const selected      = ref<SelectedInfo | null>(null);
const logs          = ref<LogEntry[]>([]);

// 弹窗
const resultModal  = ref<{ title: string; msg: string; isError: boolean } | null>(null);
const confirmModal = ref<{ items: RecommendedItem[]; total: number } | null>(null);

// DOM
const chartEl = ref<HTMLElement | null>(null);
const logEl   = ref<HTMLElement | null>(null);
let chart: echarts.ECharts | null = null;
let ro: ResizeObserver | null = null;

// ─────────────────────────────────────────────────────────────────────────────
//  工具函数
// ─────────────────────────────────────────────────────────────────────────────

function fmtBytes(b: number): string {
  if (b >= 1_073_741_824) return (b / 1_073_741_824).toFixed(2) + " GB";
  if (b >= 1_048_576)     return (b / 1_048_576).toFixed(1)     + " MB";
  if (b >= 1_024)         return (b / 1_024).toFixed(0)         + " KB";
  return b + " B";
}

function normPath(p: string): string {
  let s = p.replace(/\//g, "\\").trimEnd().replace(/\\+$/, "");
  if (/^[A-Za-z]:$/.test(s)) s += "\\";
  return s;
}

function buildDest(src: string): string {
  return normPath(src).replace(/^[A-Za-z]:/, destDrive.value.replace(/:$/, "") + ":");
}

function addLog(level: LogEntry["level"], msg: string) {
  logs.value.push({ time: new Date().toTimeString().slice(0, 8), level, msg });
  if (logs.value.length > 300) logs.value.splice(0, logs.value.length - 300);
  nextTick(() => { if (logEl.value) logEl.value.scrollTop = logEl.value.scrollHeight; });
}

// ─────────────────────────────────────────────────────────────────────────────
//  搜索过滤 + 高亮颜色注入
// ─────────────────────────────────────────────────────────────────────────────

interface ENode {
  name: string; value: number; path: string; file_count: number;
  is_junction: boolean;
  itemStyle?: { borderColor: string; borderWidth: number };
  children?: ENode[];
}

function toENode(n: DirNode, kw: string): ENode {
  const kwMatch = kw && (
    n.name.toLowerCase().includes(kw) || n.path.toLowerCase().includes(kw)
  );
  // Junction 节点显示绿色虚线边框，搜索命中显示金色边框（搜索优先级更高）
  const itemStyle = kwMatch
    ? { borderColor: "#f0c000", borderWidth: 3 }
    : n.is_junction
      ? { borderColor: "#2ea043", borderWidth: 2 }
      : undefined;

  const base: ENode = {
    name: n.name,
    value: Math.max(n.size, 1),
    path: n.path,
    file_count: n.file_count,
    is_junction: n.is_junction,
    ...(itemStyle ? { itemStyle } : {}),
  };
  if (n.children.length > 0) {
    base.children = n.children.filter(c => c.size > 0).map(c => toENode(c, kw));
  }
  return base;
}

/** 递归过滤：保留匹配节点及其父路径骨架 */
function filterTree(n: DirNode, kw: string): DirNode | null {
  const selfMatch = n.name.toLowerCase().includes(kw) || n.path.toLowerCase().includes(kw);
  const filteredChildren = n.children.map(c => filterTree(c, kw)).filter((c): c is DirNode => c !== null);
  if (selfMatch) return { ...n };
  if (filteredChildren.length > 0) {
    return { ...n, size: filteredChildren.reduce((s, c) => s + c.size, 0), children: filteredChildren };
  }
  return null;
}

const displayRoot = computed<DirNode | null>(() => {
  if (!treeRoot.value) return null;
  const kw = searchKw.value.trim().toLowerCase();
  if (!kw) return treeRoot.value;
  return filterTree(treeRoot.value, kw);
});

// ─────────────────────────────────────────────────────────────────────────────
//  ECharts
// ─────────────────────────────────────────────────────────────────────────────

function buildOption(root: DirNode): echarts.EChartsOption {
  const kw = searchKw.value.trim().toLowerCase();
  const data = root.children.filter(c => c.size > 0).map(c => toENode(c, kw));
  return {
    backgroundColor: "transparent",
    tooltip: {
      formatter: (p: any) => {
        const d = p.data as ENode;
        const junctionLine = d.is_junction
          ? `<br/><span style="color:#2ea043;font-weight:bold">✓ 状态：已重定向至其他盘（NTFS Junction）</span>`
          : "";
        return `<b>${d.name}</b>${junctionLine}<br/>${fmtBytes(d.value)}<br/>${(d.file_count ?? 0).toLocaleString()} 个文件`;
      },
    },
    series: [{
      type: "treemap", data, width: "100%", height: "100%",
      roam: false, nodeClick: "zoomToNode",
      breadcrumb: {
        show: true, height: 24,
        itemStyle: { color: "#161b22", borderColor: "#30363d", textStyle: { color: "#8b949e" } },
      },
      visibleMin: 150,
      label: {
        show: true, fontSize: 11, color: "#e6edf3",
        formatter: (p: any) =>
          p.data.value > 50_000_000
            ? `{n|${p.data.name}}\n{s|${fmtBytes(p.data.value)}}`
            : p.data.name,
        rich: {
          n: { fontSize: 12, fontWeight: "bold", color: "#e6edf3" },
          s: { fontSize: 10, color: "#8b949e" },
        },
      },
      upperLabel: {
        show: true, height: 22, color: "#fff", fontSize: 11, fontWeight: "bold",
        formatter: (p: any) => ` ${p.data.name}  ${fmtBytes(p.data.value)}`,
      },
      itemStyle: { borderColor: "#0d1117", borderWidth: 1, gapWidth: 2 },
      levels: [
        { itemStyle: { borderWidth: 3, gapWidth: 4, borderColor: "#21262d" }, upperLabel: { show: true } },
        { itemStyle: { borderWidth: 2, gapWidth: 2, borderColorSaturation: 0.7 } },
        { colorSaturation: [0.35, 0.5], itemStyle: { gapWidth: 1, borderWidth: 1, borderColorSaturation: 0.6 } },
      ],
      color: ["#1f6feb", "#2ea043", "#f0883e", "#bc8cff", "#56d364", "#d29922", "#79c0ff", "#388bfd"],
    }],
  };
}

function initChart() {
  if (!chartEl.value) return;
  chart = echarts.init(chartEl.value, null, { renderer: "canvas" });

  chart.on("click", (params: any) => { void (async () => {
    const d = params.data as ENode | undefined;
    if (!d?.path) return;
    selected.value = { name: d.name, path: d.path, size: d.value, file_count: d.file_count, isJunction: false };
    addLog("info", `选中: ${d.path}  (${fmtBytes(d.value)})`);
    // 异步检测 Junction 状态，更新按钮
    try {
      const yes = await invoke<boolean>("check_is_junction", { path: d.path });
      if (selected.value?.path === d.path) {
        selected.value = { ...selected.value, isJunction: yes };
        if (yes) addLog("info", `  └ ✓ NTFS Junction（可回滚）`);
      }
    } catch { /* 忽略 */ }
  })(); });

  ro = new ResizeObserver(() => chart?.resize());
  ro.observe(chartEl.value!);
}

// displayRoot 或 searchKw 变化时刷新图表（searchKw 触发颜色变化）
watch([displayRoot, searchKw], ([root]) => {
  if (!chart) return;
  if (!root) {
    chart.setOption({
      series: [{ type: "treemap", data: [] }],
      title: searchKw.value
        ? { text: `无匹配: "${searchKw.value}"`, left: "center", top: "center", textStyle: { color: "#8b949e", fontSize: 13 } }
        : { text: "" },
    });
    return;
  }
  chart.setOption(buildOption(root), { notMerge: true });
});

onMounted(async () => {
  initChart();
  try {
    isAdmin.value = await invoke<boolean>("check_is_admin");
    if (isAdmin.value) addLog("success", "已管理员权限运行 ✓");
    else addLog("warn", "未以管理员权限运行 — Junction 操作可能失败，请右键「以管理员身份运行」");
  } catch {
    addLog("warn", "权限检测失败");
  }
});

onUnmounted(() => { ro?.disconnect(); chart?.dispose(); chart = null; });

// ─────────────────────────────────────────────────────────────────────────────
//  扫描（目录视图）
// ─────────────────────────────────────────────────────────────────────────────

async function pickFolder() {
  try {
    const sel = await openDialog({ directory: true, multiple: false, title: "选择要扫描的目录" });
    if (sel && typeof sel === "string") { scanPath.value = sel; await startScan(); }
  } catch (e) { addLog("error", `对话框错误: ${e}`); }
}

async function startScan() {
  const p = normPath(scanPath.value.trim());
  if (!p) return;
  scanPath.value = p;
  mode.value = "tree";
  scanning.value = true;
  treeRoot.value = null;
  selected.value = null;
  searchKw.value = "";
  chart?.showLoading("default", {
    text: `扫描中 ${p}…`, color: "#388bfd",
    textColor: "#c9d1d9", maskColor: "rgba(1,4,9,0.9)", fontSize: 13,
  });
  addLog("info", `开始扫描: ${p}`);
  try {
    const root = await invoke<DirNode>("scan_disk", { path: p });
    treeRoot.value = root;
    addLog("success",
      `扫描完成: ${root.children.length} 子目录 · ${fmtBytes(root.size)} · ${root.file_count.toLocaleString()} 文件`
    );
  } catch (e) {
    addLog("error", `扫描失败: ${e}`);
    chart?.setOption({ title: { text: `扫描失败\n${e}`, left: "center", top: "center", textStyle: { color: "#f85149", fontSize: 12 } } });
  } finally {
    scanning.value = false;
    chart?.hideLoading();
  }
}

// ─────────────────────────────────────────────────────────────────────────────
//  智能分析模式
// ─────────────────────────────────────────────────────────────────────────────

const recoTotal = computed(() => recoItems.value.reduce((s, i) => s + i.size, 0));
const recoMaxSize = computed(() => Math.max(1, ...recoItems.value.map(i => i.size)));

async function doScanReco() {
  mode.value = "reco";
  recoScanning.value = true;
  recoItems.value = [];
  addLog("info", "开始智能分析预设清理路径…");
  try {
    const items = await invoke<RecommendedItem[]>("scan_recommendations");
    recoItems.value = items.sort((a, b) => b.size - a.size);
    addLog("success",
      `智能分析完成: ${items.length} 项可清理 · 预计释放 ${fmtBytes(recoTotal.value)}`
    );
  } catch (e) {
    addLog("error", `智能分析失败: ${e}`);
  } finally {
    recoScanning.value = false;
  }
}

function selectReco(item: RecommendedItem) {
  selected.value = {
    name: item.category,
    path: item.path,
    size: item.size,
    file_count: item.file_count,
    isJunction: false,
  };
  addLog("info", `选中建议项: ${item.category}  (${fmtBytes(item.size)})`);
}

function openConfirm() {
  const items = recoItems.value.filter(i => i.can_delete);
  if (!items.length) { addLog("warn", "没有可清理的建议项"); return; }
  confirmModal.value = { items, total: items.reduce((s, i) => s + i.size, 0) };
}

async function doBatchClean() {
  if (!confirmModal.value) return;
  const ids = confirmModal.value.items.map(i => i.id);
  confirmModal.value = null;
  operating.value = true;
  addLog("info", `▶ 批量清理 ${ids.length} 项…`);
  try {
    const result = await invoke<string>("clean_recommendations", { ids });
    result.split("\n").forEach(l => l.trim() && addLog(l.startsWith("✓") ? "success" : l.startsWith("✗") ? "error" : "info", l));
    // 清理完成后刷新列表
    await doScanReco();
  } catch (e) {
    addLog("error", `批量清理失败: ${e}`);
  } finally {
    operating.value = false;
  }
}

// ─────────────────────────────────────────────────────────────────────────────
//  操作命令（右栏按钮）
// ─────────────────────────────────────────────────────────────────────────────

/**
 * 统一操作执行器
 * @param refreshTreeAfter 成功后是否重新扫描 Treemap（置换/回滚操作需要，以反映 C 盘空间变化）
 */
async function run(
  fn: () => Promise<string>,
  label: string,
  successTitle: string,
  refreshTreeAfter = false,
) {
  if (!selected.value) {
    resultModal.value = { title: "未选择目录", msg: "请先在 Treemap 或建议列表中选择一个目录。", isError: true };
    return;
  }
  operating.value = true;
  addLog("info", `▶ ${label}: ${selected.value.path}`);
  try {
    const result = await fn();
    result.split("\n").forEach(l => l.trim() && addLog(l.startsWith("✓") ? "success" : "info", `  ${l}`));
    addLog("success", `✓ ${label} 完成`);
    resultModal.value = { title: successTitle, msg: result, isError: false };
    // 操作成功后自动刷新 Treemap，使空间变化实时体现
    if (refreshTreeAfter && treeRoot.value) {
      addLog("info", "  自动刷新磁盘状态…");
      await startScan();
    }
  } catch (e) {
    addLog("error", `✗ ${label} 失败: ${e}`);
    resultModal.value = { title: `${label} 失败`, msg: String(e), isError: true };
  } finally {
    operating.value = false;
  }
}

// 安全置换和回滚操作成功后自动刷新 Treemap（第 4 个参数 = true）
const doShift    = () => run(() => invoke<string>("shift_directory",    { source: normPath(selected.value!.path), destination: buildDest(selected.value!.path) }), "安全置换", "置换成功", true);
const doRollback = () => run(() => invoke<string>("rollback_directory", { junctionPath: normPath(selected.value!.path), realDataPath: buildDest(selected.value!.path) }), "回滚", "回滚成功", true);
const doDeepClean= () => run(() => invoke<string>("deep_clean",         { targetPath: normPath(selected.value!.path), appName: selected.value!.name }), "深度清理", "清理完成");
const doShred    = () => run(() => invoke<string>("shred_file",         { targetPath: normPath(selected.value!.path) }), "覆写粉碎", "粉碎完成");
</script>

<template>
  <div class="shell">

    <!-- ════════════════════ 左栏 ════════════════════ -->
    <aside class="left">

      <!-- 模式 Tab -->
      <div class="mode-bar">
        <button :class="['mtab', mode === 'tree' && 'active']" @click="mode = 'tree'">
          🗂 目录视图
        </button>
        <button
          :class="['mtab', mode === 'reco' && 'active', 'reco-tab']"
          :disabled="recoScanning"
          @click="doScanReco"
        >
          <span v-if="recoScanning" class="spin">⟳</span>
          <span v-else>✨ 智能分析</span>
        </button>
      </div>

      <!-- ─── 目录视图控件 ─── -->
      <template v-if="mode === 'tree'">
        <div class="scan-bar">
          <input
            v-model="scanPath" class="mono-input" placeholder="路径，如 C:\"
            spellcheck="false" @keyup.enter="startScan"
          />
          <button class="icon-btn" :disabled="scanning" title="选择文件夹" @click="pickFolder">📂</button>
          <button class="scan-btn" :disabled="scanning || !scanPath.trim()" @click="startScan">
            <span v-if="scanning" class="spin">⟳</span>
            <span v-else>扫描</span>
          </button>
        </div>
        <div class="search-bar">
          <span class="s-ico">🔍</span>
          <input v-model="searchKw" class="mono-input" placeholder="过滤，如 WeChat / node_modules / .log" spellcheck="false" />
          <button v-if="searchKw" class="clear-x" @click="searchKw = ''">✕</button>
        </div>
        <div v-if="searchKw && displayRoot" class="search-stat hit">
          {{ displayRoot.children.length }} 项匹配 · {{ fmtBytes(displayRoot.size) }}
          <span class="hint-dot" title="匹配节点显示金色边框">● 金框高亮</span>
        </div>
        <div v-else-if="searchKw && !displayRoot" class="search-stat miss">无匹配结果</div>
      </template>

      <!-- ─── ECharts（v-show 保持实例）─── -->
      <div ref="chartEl" class="chart-box" :class="{ hidden: mode !== 'tree' }" />

      <!-- ─── 智能分析列表 ─── -->
      <div v-if="mode === 'reco'" class="reco-panel">
        <div v-if="recoItems.length" class="reco-total">
          <span>预计可释放</span>
          <span class="reco-total-size">{{ fmtBytes(recoTotal) }}</span>
          <button class="clean-all-btn" :disabled="operating" @click="openConfirm">立即安全清理</button>
        </div>
        <div v-if="recoScanning" class="reco-empty"><span class="spin">⟳</span> 分析中…</div>
        <div v-else-if="!recoItems.length" class="reco-empty">点击【✨ 智能分析】开始扫描</div>

        <div
          v-for="item in recoItems" :key="item.id"
          class="reco-item"
          :class="{ active: selected?.path === item.path }"
          @click="selectReco(item)"
        >
          <div class="reco-cat">
            <span class="reco-dot" :style="{ background: item.color }" />
            {{ item.category }}
          </div>
          <div class="reco-path">{{ item.path }}</div>
          <div class="reco-size-row">
            <div class="reco-bar-wrap">
              <div class="reco-bar-fill"
                :style="{ width: (item.size / recoMaxSize * 100).toFixed(1) + '%', background: item.color }" />
            </div>
            <span class="reco-sz">{{ fmtBytes(item.size) }}</span>
          </div>
        </div>
      </div>

    </aside>

    <!-- ════════════════════ 右栏 ════════════════════ -->
    <div class="right">
      <div class="op-scroll">

        <!-- 标题行 + 权限徽章 -->
        <div class="brand-row">
          <div>
            <h1 class="brand">CclearMax</h1>
            <p class="brand-sub">C 盘释放工具 · 深度清理 · 反取证粉碎</p>
          </div>
          <div v-if="isAdmin === false" class="admin-badge warn" title="请右键以管理员身份运行">⚠ 非管理员</div>
          <div v-else-if="isAdmin === true" class="admin-badge ok">✓ 管理员</div>
        </div>

        <!-- 目标盘 -->
        <div class="row gap-8 mt">
          <span class="label">置换目标盘</span>
          <input v-model="destDrive" class="mini-input" maxlength="3" placeholder="D:" />
        </div>

        <!-- 选中信息卡 -->
        <div v-if="selected" class="card mt">
          <div class="card-head">
            <span class="card-name">{{ selected.name }}</span>
            <span v-if="selected.isJunction" class="badge-j">Junction</span>
          </div>
          <div class="card-path">{{ selected.path }}</div>
          <div class="row gap-6 mt-sm">
            <span class="tag">{{ fmtBytes(selected.size) }}</span>
            <span class="tag">{{ selected.file_count.toLocaleString() }} 文件</span>
          </div>
          <div class="dest-hint">⇒ {{ buildDest(selected.path) }}</div>
        </div>
        <div v-else class="empty-hint mt">← 在 Treemap 中点击一个目录块</div>

        <!-- 操作按钮 -->
        <div class="actions mt">
          <button class="op-btn shift"
            :disabled="!selected || operating || selected.isJunction"
            :title="selected?.isJunction ? '该目录已是联接点，无需再次置换' : 'robocopy /COPY:DAT + NTFS Junction'"
            @click="doShift">
            <span class="ico">⇒</span> 安全置换到 {{ destDrive }} 盘
            <span v-if="selected?.isJunction" class="btn-sub">（已置换）</span>
          </button>

          <button class="op-btn rollback"
            :disabled="!selected || operating || !selected.isJunction"
            :title="selected && !selected.isJunction ? '非 Junction，无需回滚' : '删除 Junction + robocopy /MOVE 还原'"
            @click="doRollback">
            <span class="ico">⇐</span> 移回 C 盘（回滚）
            <span v-if="selected && !selected.isJunction" class="btn-sub">（非 Junction）</span>
          </button>

          <div class="sep" />

          <button class="op-btn clean" :disabled="!selected || operating" @click="doDeepClean"
            title="删除目录 + 注册表 + AppData">
            <span class="ico">✕</span> 连根拔起清理
          </button>

          <button class="op-btn shred" :disabled="!selected || operating" @click="doShred"
            title="0x00 全量覆写 + sync_all + 删除">
            <span class="ico">⚠</span> 彻底覆写粉碎
          </button>
        </div>

        <div v-if="operating" class="op-hint"><span class="spin">⟳</span> 操作执行中…</div>
      </div>

      <!-- ── 日志区 ── -->
      <div class="log-panel">
        <div class="log-title">
          <span class="log-dot" /> 操作日志
          <span class="log-count">{{ logs.length }}</span>
          <button class="log-clear" @click="logs = []">清空</button>
        </div>
        <div ref="logEl" class="log-scroll">
          <div v-for="(e, i) in logs" :key="i" class="log-line" :class="e.level">
            <span class="log-time">{{ e.time }}</span>
            <span class="log-lv">{{ { info: "[*]", success: "[+]", error: "[!]", warn: "[~]" }[e.level] }}</span>
            <span class="log-msg">{{ e.msg }}</span>
          </div>
          <div v-if="!logs.length" class="log-empty">暂无日志</div>
        </div>
      </div>
    </div>

    <!-- ════════════════════ 弹窗层 ════════════════════ -->
    <Teleport to="body">

      <!-- 结果弹窗 -->
      <div v-if="resultModal" class="overlay" @click.self="resultModal = null">
        <div class="dialog" :class="{ err: resultModal.isError }">
          <div class="dialog-title">{{ resultModal.title }}</div>
          <pre class="dialog-body">{{ resultModal.msg }}</pre>
          <button class="op-btn" style="align-self:flex-end;background:#21262d;color:#c9d1d9" @click="resultModal = null">关闭</button>
        </div>
      </div>

      <!-- 批量清理确认弹窗 -->
      <div v-if="confirmModal" class="overlay" @click.self="confirmModal = null">
        <div class="dialog confirm-dialog">
          <div class="dialog-title">⚠ 确认批量清理？</div>
          <p class="confirm-sub">以下目录内容将被<b>永久删除</b>，操作不可撤销：</p>
          <div class="confirm-list">
            <div v-for="item in confirmModal.items" :key="item.id" class="confirm-row">
              <span class="confirm-dot" :style="{ background: item.color }" />
              <span class="confirm-cat">{{ item.category }}</span>
              <span class="confirm-sz">{{ fmtBytes(item.size) }}</span>
            </div>
          </div>
          <div class="confirm-total">预计释放空间：<b>{{ fmtBytes(confirmModal.total) }}</b></div>
          <div class="confirm-actions">
            <button class="op-btn" style="background:#21262d;color:#8b949e;flex:1" @click="confirmModal = null">取消</button>
            <button class="op-btn shred" style="flex:2" @click="doBatchClean">
              <span class="ico">✕</span> 确认清理
            </button>
          </div>
        </div>
      </div>

    </Teleport>
  </div>
</template>

<style scoped>
*, *::before, *::after { box-sizing: border-box; }

.shell {
  display: flex; height: 100vh; width: 100vw; overflow: hidden;
  background: #0d1117; color: #c9d1d9;
  font-family: "Segoe UI", "Microsoft YaHei UI", monospace; font-size: 13px;
}

/* ── 左栏 ── */
.left {
  width: 430px; min-width: 280px; flex-shrink: 0;
  display: flex; flex-direction: column;
  border-right: 1px solid #21262d; background: #010409; overflow: hidden;
}

/* 模式 Tab */
.mode-bar {
  flex-shrink: 0; display: flex; gap: 1px;
  background: #21262d; border-bottom: 1px solid #21262d;
}
.mtab {
  flex: 1; padding: 8px 6px; background: #010409; border: none;
  color: #8b949e; font-size: 12px; cursor: pointer; transition: background .15s;
}
.mtab:hover:not(:disabled) { background: #161b22; color: #c9d1d9; }
.mtab.active   { background: #0d1117; color: #58a6ff; border-bottom: 2px solid #388bfd; }
.mtab.reco-tab.active { color: #f0c000; border-bottom-color: #f0c000; }
.mtab:disabled { opacity: .5; cursor: not-allowed; }

/* 扫描栏 / 搜索栏 */
.scan-bar, .search-bar {
  flex-shrink: 0; display: flex; align-items: center; gap: 5px; padding: 8px 8px 4px;
}
.search-bar { padding-top: 2px; }

.mono-input {
  flex: 1; min-width: 0; background: #161b22; border: 1px solid #30363d;
  border-radius: 4px; color: #c9d1d9; padding: 5px 8px; font-size: 12px; outline: none;
  font-family: "Cascadia Code", "Consolas", monospace;
}
.mono-input:focus { border-color: #388bfd; }

.icon-btn {
  flex-shrink: 0; background: #21262d; border: 1px solid #30363d;
  border-radius: 4px; color: #c9d1d9; padding: 4px 8px; font-size: 14px; cursor: pointer;
}
.icon-btn:hover:not(:disabled) { background: #2d333b; }
.icon-btn:disabled { opacity: .4; cursor: not-allowed; }

.scan-btn {
  flex-shrink: 0; background: #1f6feb; border: none; border-radius: 4px;
  color: #fff; padding: 5px 12px; font-size: 12px; cursor: pointer; min-width: 52px;
}
.scan-btn:hover:not(:disabled) { background: #388bfd; }
.scan-btn:disabled { opacity: .4; cursor: not-allowed; }

.s-ico   { color: #8b949e; font-size: 12px; flex-shrink: 0; }
.clear-x { background: none; border: none; color: #8b949e; cursor: pointer; padding: 0 4px; font-size: 11px; }
.clear-x:hover { color: #f85149; }

.search-stat {
  flex-shrink: 0; font-size: 11px; padding: 2px 10px 5px;
  border-bottom: 1px solid #21262d;
}
.search-stat.hit  { color: #f0c000; }
.search-stat.miss { color: #8b949e; }
.hint-dot { margin-left: 6px; font-size: 10px; opacity: .7; }

/* ECharts */
.chart-box { flex: 1; min-height: 0; overflow: hidden; }
.chart-box.hidden { display: none; }

/* 智能分析列表 */
.reco-panel {
  flex: 1; min-height: 0; overflow-y: auto; display: flex; flex-direction: column;
  scrollbar-width: thin; scrollbar-color: #30363d #010409;
}
.reco-total {
  flex-shrink: 0; display: flex; align-items: center; gap: 8px;
  padding: 8px 10px; border-bottom: 1px solid #21262d;
  font-size: 12px; color: #8b949e;
}
.reco-total-size { font-weight: 700; font-size: 14px; color: #f0c000; }
.clean-all-btn {
  margin-left: auto; background: #2ea043; border: none; border-radius: 5px;
  color: #fff; padding: 4px 12px; font-size: 12px; cursor: pointer;
}
.clean-all-btn:hover:not(:disabled) { background: #3fb950; }
.clean-all-btn:disabled { opacity: .4; cursor: not-allowed; }

.reco-empty { padding: 20px 12px; color: #444c56; font-size: 12px; text-align: center; display: flex; align-items: center; justify-content: center; gap: 8px; }

.reco-item {
  flex-shrink: 0; padding: 9px 10px; border-bottom: 1px solid #161b22;
  cursor: pointer; transition: background .12s;
}
.reco-item:hover { background: #161b22; }
.reco-item.active { background: #1a2233; border-left: 3px solid #388bfd; padding-left: 7px; }

.reco-cat  { display: flex; align-items: center; gap: 6px; font-weight: 600; color: #e6edf3; font-size: 12px; }
.reco-dot  { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; }
.reco-path { font-size: 10px; color: #8b949e; margin: 3px 0 5px 14px; word-break: break-all; font-family: "Cascadia Code", monospace; }
.reco-size-row { display: flex; align-items: center; gap: 8px; margin-left: 14px; }
.reco-bar-wrap { flex: 1; height: 4px; background: #21262d; border-radius: 2px; overflow: hidden; }
.reco-bar-fill { height: 100%; border-radius: 2px; transition: width .4s; }
.reco-sz { font-size: 11px; color: #8b949e; flex-shrink: 0; min-width: 56px; text-align: right; font-variant-numeric: tabular-nums; }

/* ── 旋转动画 ── */
.spin { display: inline-block; animation: spin .9s linear infinite; }
@keyframes spin { to { transform: rotate(360deg); } }

/* ── 右栏 ── */
.right { flex: 1; min-width: 0; display: flex; flex-direction: column; overflow: hidden; }

.op-scroll {
  flex: 1; min-height: 0; overflow-y: auto; padding: 20px 24px 14px;
  display: flex; flex-direction: column;
  scrollbar-width: thin; scrollbar-color: #30363d #010409;
}

.brand-row { display: flex; align-items: flex-start; justify-content: space-between; }
.brand     { font-size: 24px; font-weight: 700; color: #58a6ff; letter-spacing: 2px; margin: 0 0 2px; }
.brand-sub { font-size: 12px; color: #8b949e; margin: 0; }

.admin-badge {
  font-size: 11px; border-radius: 4px; padding: 3px 8px;
  font-weight: 600; flex-shrink: 0; margin-top: 4px;
}
.admin-badge.ok   { background: #0d2c19; color: #3fb950; border: 1px solid #2ea04340; }
.admin-badge.warn { background: #2d1900; color: #d29922; border: 1px solid #d2992240; }

.row { display: flex; align-items: center; }
.gap-6 { gap: 6px; } .gap-8 { gap: 8px; }
.mt { margin-top: 14px; } .mt-sm { margin-top: 8px; }
.label { color: #8b949e; font-size: 12px; white-space: nowrap; }
.mini-input {
  width: 68px; background: #161b22; border: 1px solid #30363d;
  border-radius: 4px; color: #c9d1d9; padding: 4px 8px;
  font-size: 13px; text-align: center; outline: none;
}
.mini-input:focus { border-color: #388bfd; }

.card {
  background: #161b22; border: 1px solid #30363d; border-radius: 8px;
  padding: 12px 14px; display: flex; flex-direction: column; gap: 4px;
}
.card-head { display: flex; align-items: center; gap: 8px; }
.card-name { font-size: 15px; font-weight: 600; color: #e6edf3; }
.badge-j   { font-size: 10px; background: #1f3558; color: #58a6ff; border: 1px solid #388bfd44; border-radius: 4px; padding: 1px 6px; }
.card-path { font-size: 11px; color: #8b949e; word-break: break-all; font-family: "Cascadia Code", monospace; }
.tag {
  background: #21262d; border-radius: 4px; padding: 2px 8px;
  font-size: 11px; color: #58a6ff; font-variant-numeric: tabular-nums;
}
.dest-hint  { font-size: 11px; color: #56d364; margin-top: 2px; }
.empty-hint { color: #8b949e; font-size: 12px; padding: 14px 0 4px; }

.actions { display: flex; flex-direction: column; gap: 7px; max-width: 360px; margin-top: 14px; }

.op-btn {
  display: flex; align-items: center; gap: 8px;
  padding: 9px 14px; border: none; border-radius: 6px;
  font-size: 13px; font-weight: 500; cursor: pointer;
  transition: filter .15s; text-align: left;
}
.op-btn:disabled { opacity: .28; cursor: not-allowed; }
.op-btn:not(:disabled):hover  { filter: brightness(1.15); }
.op-btn:not(:disabled):active { filter: brightness(.9); }
.ico     { font-size: 14px; width: 16px; text-align: center; flex-shrink: 0; }
.btn-sub { font-size: 11px; opacity: .6; margin-left: auto; }

.op-btn.shift    { background: #1f6feb; color: #fff; }
.op-btn.rollback { background: transparent; color: #58a6ff; border: 1px solid #388bfd44; }
.op-btn.clean    { background: transparent; color: #f0883e; border: 1px solid #f0883e44; }
.op-btn.shred    { background: transparent; color: #f85149; border: 1px solid #f8514944; }

.sep { height: 1px; background: #21262d; margin: 3px 0; }
.op-hint { margin-top: 10px; font-size: 12px; color: #f0883e; display: flex; align-items: center; gap: 6px; }

/* ── 日志 ── */
.log-panel {
  flex-shrink: 0; height: 174px; border-top: 1px solid #21262d;
  display: flex; flex-direction: column; background: #010409;
}
.log-title {
  flex-shrink: 0; display: flex; align-items: center; gap: 6px;
  padding: 5px 12px; border-bottom: 1px solid #21262d; font-size: 11px; color: #8b949e;
}
.log-dot   { width: 6px; height: 6px; border-radius: 50%; background: #2ea043; flex-shrink: 0; }
.log-count { margin-left: auto; background: #21262d; border-radius: 10px; padding: 0 6px; }
.log-clear { background: none; border: none; color: #8b949e; cursor: pointer; font-size: 11px; padding: 0 4px; }
.log-clear:hover { color: #c9d1d9; }

.log-scroll {
  flex: 1; overflow-y: auto; padding: 4px 8px;
  font-family: "Cascadia Code", "Consolas", monospace; font-size: 11px; line-height: 1.65;
  scrollbar-width: thin; scrollbar-color: #30363d #010409;
}
.log-line { display: flex; gap: 6px; white-space: pre-wrap; word-break: break-all; }
.log-time { color: #444c56; flex-shrink: 0; }
.log-lv   { flex-shrink: 0; font-weight: bold; }

.log-line.info    .log-lv  { color: #388bfd; }
.log-line.info    .log-msg { color: #8b949e; }
.log-line.success .log-lv  { color: #3fb950; }
.log-line.success .log-msg { color: #56d364; }
.log-line.error   .log-lv, .log-line.error .log-msg { color: #f85149; }
.log-line.warn    .log-lv  { color: #d29922; }
.log-line.warn    .log-msg { color: #e3b341; }
.log-empty { color: #444c56; padding: 8px 4px; }

/* ── 弹窗 ── */
.overlay {
  position: fixed; inset: 0; background: rgba(0,0,0,.78);
  display: flex; align-items: center; justify-content: center; z-index: 999;
}
.dialog {
  background: #161b22; border: 1px solid #30363d; border-radius: 10px;
  padding: 22px 26px; max-width: 520px; width: 90%;
  display: flex; flex-direction: column; gap: 12px;
  box-shadow: 0 20px 60px rgba(0,0,0,.7);
}
.dialog.err { border-color: #f8514966; }
.dialog.confirm-dialog { max-width: 460px; }
.dialog-title { font-size: 15px; font-weight: 600; color: #e6edf3; }
.dialog.err .dialog-title { color: #f85149; }
.dialog-body {
  background: #010409; border: 1px solid #21262d; border-radius: 6px;
  padding: 10px 12px; font-size: 12px; color: #8b949e;
  white-space: pre-wrap; word-break: break-all;
  max-height: 260px; overflow-y: auto; margin: 0;
  font-family: "Cascadia Code", monospace; line-height: 1.6;
}

.confirm-sub { font-size: 12px; color: #8b949e; margin: 0; }
.confirm-list {
  background: #010409; border: 1px solid #21262d; border-radius: 6px;
  padding: 8px 10px; display: flex; flex-direction: column; gap: 6px;
  max-height: 220px; overflow-y: auto;
}
.confirm-row { display: flex; align-items: center; gap: 8px; }
.confirm-dot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; }
.confirm-cat { flex: 1; font-size: 12px; color: #c9d1d9; }
.confirm-sz  { font-size: 11px; color: #8b949e; font-variant-numeric: tabular-nums; }
.confirm-total { font-size: 12px; color: #8b949e; text-align: right; }
.confirm-total b { color: #f0c000; }
.confirm-actions { display: flex; gap: 8px; margin-top: 4px; }
</style>
