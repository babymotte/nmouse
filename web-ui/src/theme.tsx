import { createEffect, createSignal } from "solid-js";

/** `system` follows the operating system's light/dark setting. */
export type Theme = "system" | "light" | "dark";

const STORAGE_KEY = "nmouse-theme";

function storedTheme(): Theme {
  const stored = localStorage.getItem(STORAGE_KEY);
  return stored === "light" || stored === "dark" ? stored : "system";
}

export const [theme, setTheme] = createSignal<Theme>(storedTheme());

/** Applies the selected theme to the document; render once at the root. */
export function ThemeApplier() {
  createEffect(() => {
    const t = theme();
    if (t === "system") {
      document.documentElement.removeAttribute("data-theme");
      localStorage.removeItem(STORAGE_KEY);
    } else {
      document.documentElement.setAttribute("data-theme", t);
      localStorage.setItem(STORAGE_KEY, t);
    }
  });
  return null;
}
