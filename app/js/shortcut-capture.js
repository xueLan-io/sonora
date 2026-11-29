export const DEFAULT_SHORTCUTS = { toggle: "Ctrl+Alt+Space", next: "Ctrl+Alt+Right", previous: "Ctrl+Alt+Left", show: "Ctrl+Alt+Home", lyrics: "Ctrl+Alt+L" };

// Use physical key codes so Chinese IME and keyboard layout do not alter bindings.
export function shortcutFromEvent(event) {
  if (event.isComposing || event.repeat) return null;
  if (event.code === "Escape") return { cancel: true };
  if (/^(Control|Alt|Shift|Meta)(Left|Right)$/.test(event.code)) return null;
  const aliases = { Space: "Space", ArrowLeft: "Left", ArrowRight: "Right", ArrowUp: "Up", ArrowDown: "Down", Home: "Home", End: "End" };
  const key = aliases[event.code] || (/^Key[A-Z]$/.test(event.code) ? event.code.slice(3) : /^Digit[0-9]$/.test(event.code) ? event.code.slice(5) : /^F([1-9]|1[0-9]|2[0-4])$/.test(event.code) ? event.code : null);
  if (!key) return { error: "请选择字母、数字、方向键、空格、Home / End 或 F1–F24" };
  if (!event.ctrlKey && !event.altKey && !event.metaKey) return { error: "请同时按住 Ctrl、Alt 或 Win，再按一个主键" };
  return { value: [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift", event.metaKey && "Win", key].filter(Boolean).join("+") };
}
