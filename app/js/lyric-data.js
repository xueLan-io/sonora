// Separate timelines remain separate in storage. Only the display aligns them.
export function translationFor(lyrics, line, index) {
  const translations = lyrics?.translations || [];
  if (!lyrics?.is_synced) return translations[index]?.text || "";
  let nearest = null, distance = 801;
  for (const translated of translations) {
    const delta = Math.abs(translated.time_ms - line.time_ms);
    if (delta < distance) { nearest = translated; distance = delta; }
  }
  return nearest?.text || "";
}

export function lyricDisplay(lyrics, line, index, mode) {
  const translation = translationFor(lyrics, line, index);
  return {
    primary: mode === "translation" && translation ? translation : (line.text || "间奏"),
    secondary: mode === "bilingual" ? translation : "",
    translated: mode === "translation" && Boolean(translation),
  };
}
