// Shared by the actual lyrics window and its separate style editor.
export const lyricStyleDefaults = {
  color_mode: "gradient", sung_colors: ["#69E4FF", "#BBA6FF", "#FFB4D5"], gradient_angle: 90,
  unsung_color: "#FFFFFF", translation_color: "#E5E5EE", translation_follow: true, outline_color: "#14131B", outline_width: 1, shadow: true,
};
export const lyricPalettes = [
  { name: "晴空粉紫", colors: ["#69E4FF", "#BBA6FF", "#FFB4D5"] },
  { name: "薄荷青蓝", colors: ["#7FFFCB", "#5EDFFF", "#8EA8FF"] },
  { name: "落日暖橙", colors: ["#FFE59A", "#FFB17A", "#FF8DA8"] },
  { name: "莓果霓虹", colors: ["#FF99CB", "#D4A0FF", "#99BFFF"] },
  { name: "经典金黄", colors: ["#FFF9B0", "#FFE06D", "#FFBD55"] },
];
export function lyricStyle(config = {}) {
  const c = { ...lyricStyleDefaults, ...config };
  const colors = c.color_mode === "solid" ? [c.sung_colors[0], c.sung_colors[0]] : c.sung_colors;
  return {
    "--dl-sung": `linear-gradient(${c.gradient_angle}deg,${colors.join(",")})`,
    "--dl-unsung": c.unsung_color, "--dl-translation": c.translation_color,
    "--dl-outline": c.outline_color, "--dl-outline-width": `${c.outline_width}px`,
    "--dl-shadow": c.shadow ? "0 1px 2px #000a" : "none",
  };
}
export function applyLyricStyle(node, config) {
  for (const [name, value] of Object.entries(lyricStyle(config))) node.style.setProperty(name, value);
}
