import { defineConfig } from "vite";
import { copyFileSync, cpSync, mkdirSync, rmSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";

// @ts-expect-error process is a nodejs global
const host = process.env.TAURI_DEV_HOST;
// The platform `tauri build` builds for (it sets this for beforeBuildCommand).
// @ts-expect-error process is a nodejs global
const platform: string = process.env.TAURI_ENV_PLATFORM || "";
// Windows never draws with the Noto CJK fonts: its own (Microsoft YaHei UI,
// JhengHei UI) come first in --cjk-font-stack and are on every Windows 10/11.
// Linux needs them. 5.2 MB a build, nearly all of it incompressible.
const dropCjkFonts = platform === "windows";
const CJK_FONTS = ["noto-sans-sc", "noto-sans-tc"];

// A release's public folder: the files git tracks under public/, never what
// else lies there on the building PC (a stale index.html, an old copy of the
// translations shipped in 2.1.17), plus what the plugin below adds to it.
// Without git (a source tarball), public/ as it is.
// @ts-expect-error process is a nodejs global
const root: string = process.cwd();
function freshPublic(): string | null {
  let files: string[];
  try {
    files = execFileSync("git", ["ls-files", "-z", "public"], { cwd: root, encoding: "utf8" }).split("\0").filter(Boolean);
  } catch {
    return null;
  }
  if (!files.length) return null;
  const out = join(root, ".public-build");
  rmSync(out, { recursive: true, force: true });
  for (const file of files) {
    const rel = file.slice("public/".length);
    if (dropCjkFonts && CJK_FONTS.some((font) => rel.startsWith(`vendor/fonts/${font}/`))) continue;
    mkdirSync(dirname(join(out, rel)), { recursive: true });
    copyFileSync(join(root, file), join(out, rel));
  }
  return out;
}

// https://vite.dev/config/
export default defineConfig(async ({ command }) => {
  const publicDir = command === "build" ? freshPublic() : null;
  return {
    publicDir: publicDir ?? "public",

    plugins: [{
      name: "ui-resources",
      configResolved(config) {
        const dataDir = join(config.publicDir, "data");
        mkdirSync(dataDir, { recursive: true });
        copyFileSync(join(config.root, "src/data/skill_icons.json"), join(dataDir, "skill_icons.json"));
        // Buff icons for Details (read when its Buffs section first opens).
        copyFileSync(join(config.root, "src/data/abnormals.json"), join(dataDir, "abnormals.json"));
        // The translations, read by the pages and (built into the app) by the
        // meter itself: data_files.rs. Shipped only here.
        cpSync(join(config.root, "src/data/i18n"), join(config.publicDir, "i18n"), { recursive: true });
      },
      // Without the CJK fonts (Windows), no links to them.
      transformIndexHtml(html) {
        if (!dropCjkFonts) return html;
        return html.replace(/\s*<link[^>]*href="\/vendor\/fonts\/noto-sans-(?:sc|tc)\/index\.css"[^>]*\/>/g, "");
      },
    }],

    // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
    //
    // 1. prevent Vite from obscuring rust errors
    clearScreen: false,
    // 2. tauri expects a fixed port, fail if that port is not available
    server: {
      port: 1420,
      strictPort: true,
      host: host || false,
      hmr: host
        ? {
            protocol: "ws",
            host,
            port: 1421,
          }
        : undefined,
      watch: {
        // 3. tell Vite to ignore watching `src-tauri`
        ignored: ["**/src-tauri/**"],
      },
    },
  };
});
