import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

// 开发时把接口代理到后端，免得本地起服务还要处理跨域。
// 构建产物落在 dist，由 Rust 侧 rust-embed 编进二进制。
//
// Tailwind v4 只服务控制台（src/console/theme.css 里按层引入，
// 跳过 preflight），主聊天界面的 styles.css 不受影响。
export default defineConfig({
  plugins: [react(), tailwindcss()],
  base: '/',
  build: {
    outDir: 'dist',
    emptyOutDir: true,
  },
  server: {
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:5701',
        changeOrigin: true,
      },
    },
  },
})
