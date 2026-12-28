import { defineConfig } from "vite";
import solid from "vite-plugin-solid";

const backend = process.env.NMOUSE_BACKEND ?? "127.0.0.1:8080";

export default defineConfig({
  plugins: [solid()],
  server: {
    proxy: {
      "/api": { target: `http://${backend}` },
      "/ws": { target: `ws://${backend}`, ws: true, rewriteWsOrigin: true },
    },
  },
});
