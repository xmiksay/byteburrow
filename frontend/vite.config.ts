import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// https://vite.dev/config/
export default defineConfig({
  plugins: [vue()],
  server: {
    proxy: {
      '/api': {
        target: 'http://localhost:3000',
        changeOrigin: true,
      },
      // Public thumbnails (#119) live outside /api; /icons is in public/.
      '/thumbnail': {
        target: 'http://localhost:3000',
        changeOrigin: true,
      },
    },
  },
})
