import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed port and does not want vite to obscure Rust errors.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    // Listen on every interface, not just loopback.
    //
    // The desktop app loads the frontend from localhost, so loopback
    // alone would do — but then nobody outside this machine can open
    // it. Binding 0.0.0.0 lets the sandbox's preview proxy reach the
    // same server, so the UI can be looked at in a browser without
    // rebuilding anything.
    host: true,
    port: 1420,
    strictPort: true,
    // The preview proxy arrives with its own Host header
    // (`<port>-<sandbox>.e2b.app`), which vite's DNS-rebinding guard
    // would otherwise reject. This is a development server on a
    // developer machine, so the guard buys nothing here.
    allowedHosts: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  resolve: {
    alias: [
      { find: /^exceljs$/, replacement: "exceljs/dist/exceljs.min.js" },
    ],
  },
  build: {
    target: "esnext",
    // Keep the bundle inspectable in pre-alpha.
    minify: false,
    sourcemap: true,
  },
});
