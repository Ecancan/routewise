import { fileURLToPath, URL } from 'node:url'
import tailwindcss from '@tailwindcss/vite'
import react from '@vitejs/plugin-react'
// `vitest/config` re-exports Vite's `defineConfig` already merged with the
// `test` field's types, so this one import replaces both the separate
// `vite` import and the `/// <reference types="vitest/config" />` triple
// slash directive oxlint flags.
import { configDefaults, defineConfig } from 'vitest/config'

// https://vite.dev/config/
// Build output is committed under data/ and served by the Rust binary, so no
// Node is required at install or run time.
export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
  },
  base: '/dashboard/',
  build: {
    outDir: '../data/dashboard',
    emptyOutDir: true,
    assetsDir: 'assets',
    // recharts + Radix in one internal-tool bundle; served once and cached as immutable.
    chunkSizeWarningLimit: 1000,
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
    css: false,
    // Playwright owns e2e/**: it has its own `test` global and must never
    // be collected by vitest (and vice versa -- vitest unit specs don't
    // belong to the Playwright run either).
    exclude: [...configDefaults.exclude, 'e2e/**'],
    coverage: {
      provider: 'v8',
      reporter: ['text', 'html'],
    },
  },
})
