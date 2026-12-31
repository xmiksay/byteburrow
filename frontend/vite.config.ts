import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import spec from './openapi.json' with { type: 'json' }

// Server limits the client checks before sending, taken from the OpenAPI spec
// (generated from the Rust code, `make openapi-generate`) so they cannot drift.
const maxExpiresInDays = spec.components.schemas.ShareEntryRequest.properties.expires_in_days.maximum

// https://vite.dev/config/
export default defineConfig({
  plugins: [vue()],
  define: {
    __MAX_EXPIRES_IN_DAYS__: JSON.stringify(maxExpiresInDays),
  },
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
