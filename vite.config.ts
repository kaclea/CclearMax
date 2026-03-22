import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

// Tauri 开发服务器固定端口，避免每次重启端口变化
const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [vue()],

  // 防止 Vite 模糊匹配 localhost 导致 Tauri 无法连接
  clearScreen: false,

  server: {
    port: 5173,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 5174,
        }
      : undefined,
    watch: {
      // 忽略 Rust 编译产物，防止无意义的热重载
      ignored: ["**/src-tauri/**"],
    },
  },

  // 生产构建输出到 dist/，与 tauri.conf.json frontendDist 对齐
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },

  // 环境变量前缀（TAURI_ 开头的变量注入到前端）
  envPrefix: ["VITE_", "TAURI_ENV_*"],
});
