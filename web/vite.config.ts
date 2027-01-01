import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

// 开发时接口转给服务端
const backend = process.env['MULIAO_BACKEND'] ?? 'http://127.0.0.1:1090'

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: { proxy: { '/api': backend, '/site': backend } },
})
