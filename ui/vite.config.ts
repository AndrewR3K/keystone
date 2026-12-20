import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// Dev: `npm run dev` proxies the API to a running engine (keystone serve).
// Start the engine with KEYSTONE_DEV_ORIGIN=http://localhost:5173 so it accepts the dev origin.
export default defineConfig({
  plugins: [vue()],
  build: { outDir: 'dist', emptyOutDir: true, chunkSizeWarningLimit: 8000 },
  server: {
    port: 5173,
    proxy: { '/api': { target: 'http://127.0.0.1:4317', changeOrigin: true } },
  },
})
