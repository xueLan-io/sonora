import { el } from "./ui.js";
export const toolSection = (title, ...content) => el("section", { class: "tool-section" }, el("h3", {}, title), ...content);
export const toolNote = (title, ...content) => el("details", { class: "tool-note" }, el("summary", {}, title), ...content);
export const toolField = (label, input) => el("label", { class: "tool-field" }, el("span", {}, label), input);
export const formatTags = names => el("div", { class: "format-tags" }, ...names.map(name => el("span", {}, name)));
