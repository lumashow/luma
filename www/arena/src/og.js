// The link-preview image at /arena/og.png: the current standings drawn as SVG and rasterised with resvg.
import { initWasm, Resvg } from "@resvg/resvg-wasm";
import wasm from "@resvg/resvg-wasm/index_bg.wasm";
import inter from "./fonts/inter.ttf";
import interMedium from "./fonts/inter-medium.ttf";
import mono from "./fonts/jetbrains-mono.ttf";
import serif from "./fonts/newsreader.ttf";
import serifItalic from "./fonts/newsreader-italic.ttf";

const W = 1200, H = 630, PAD = 64;
const ROWS = 8, ROW = 44, TOP = 176;
const BAR_X0 = PAD + 44 + 330 + 24, BAR_X1 = W - PAD - 86 - 24;
const EMBER = "#e3a076";
const FONTS = [inter, interMedium, mono, serif, serifItalic].map(b => new Uint8Array(b));

const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const sans = (size, weight = 400) => `font-family="Inter" font-size="${size}" font-weight="${weight}"`;
const MONO = `font-family="JetBrains Mono"`;
const SERIF = `font-family="Newsreader"`;

export function ogSvg(board, opts = {}) {
  const tall = !!opts.tall;
  const rowH = tall ? 76 : ROW;
  const topY = tall ? 196 : TOP;
  const barX0 = tall ? PAD + 40 + 350 + 24 : BAR_X0;
  const models = [...board.models].sort((a, b) => b.rating - a.rating).slice(0, tall ? 4 : ROWS);
  const lo = Math.floor(Math.min(...models.map(m => m.low), 1500) / 100) * 100;
  const hi = Math.ceil(Math.max(...models.map(m => m.high), 1500) / 100) * 100;
  const x = v => barX0 + (Math.max(lo, Math.min(hi, v)) - lo) / (hi - lo) * (BAR_X1 - barX0);
  const bottom = topY + rowH * Math.max(models.length, 1);
  const updated = board.updated ? new Date(board.updated) : null;
  const day = updated && !isNaN(updated)
    ? updated.toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric", timeZone: "UTC" })
    : "";

  const ticks = [];
  for (let v = lo; v <= hi && models.length; v += 100) {
    ticks.push(`<line x1="${x(v)}" y1="${topY}" x2="${x(v)}" y2="${bottom}" stroke="#181818"/>`,
      `<text x="${x(v)}" y="${bottom + 24}" text-anchor="middle" ${MONO} font-size="12" fill="#555">${v}</text>`);
  }
  if (models.length && lo < 1500 && 1500 < hi) ticks.push(`<line x1="${x(1500)}" y1="${topY}" x2="${x(1500)}" y2="${bottom}" stroke="#3a3a3a" stroke-dasharray="4 4"/>`);

  const nameCounts = new Map();
  for (const m of models) {
    const n = String(m.name || m.model);
    nameCounts.set(n, (nameCounts.get(n) || 0) + 1);
  }
  const rows = models.map((m, i) => {
    const cy = topY + rowH * i + rowH / 2, top = i === 0;
    const name = String(m.name || m.model);
    let labelSvg;
    if (tall) {
      const sub = m.subtitle ? `<text x="${PAD + 40}" y="${cy + 18}" ${sans(15)} fill="#7a7a7a">${esc(m.subtitle)}</text>` : "";
      labelSvg = `<text x="${PAD + 40}" y="${m.subtitle ? cy - 4 : cy + 7}" ${sans(21, 500)} fill="${top ? "#fbfaf7" : "#e8e6e1"}">${esc(name)}</text>${sub}`;
    } else {
      const showEffort = (nameCounts.get(name) || 0) > 1 && m.effort;
      const eff = showEffort ? `<tspan dx="8" ${SERIF} font-style="italic" font-size="17" fill="#a8a59e">${esc(String(m.effort).toLowerCase())}</tspan>` : "";
      const maker = !showEffort && name.length + String(m.maker || "").length <= 28 && m.maker
        ? `<tspan dx="10" ${sans(15)} fill="#6f6f6f">${esc(m.maker)}</tspan>` : "";
      labelSvg = `<text x="${PAD + 44}" y="${cy + 7}" ${sans(20, 500)} fill="${top ? "#fbfaf7" : "#e8e6e1"}">${esc(name)}${eff}${maker}</text>`;
    }
    return `<text x="${PAD}" y="${cy + 6}" ${MONO} font-size="17" fill="${top ? EMBER : "#5e5e5e"}">${i + 1}</text>
${labelSvg}
<rect x="${x(m.low)}" y="${cy - 3}" width="${Math.max(0, x(m.high) - x(m.low))}" height="6" rx="3" fill="${top ? "rgba(227,160,118,0.35)" : "#3a3a3a"}"/>
${top ? `<circle cx="${x(m.rating)}" cy="${cy}" r="16" fill="url(#halo)"/>` : ""}<circle cx="${x(m.rating)}" cy="${cy}" r="6" fill="${top ? EMBER : "#e8e6e1"}"/>
<text x="${W - PAD}" y="${cy + 7}" text-anchor="end" ${MONO} font-size="21" fill="${top ? EMBER : "#e8e6e1"}">${Math.round(m.rating)}</text>
<line x1="${PAD}" y1="${topY + rowH * (i + 1)}" x2="${W - PAD}" y2="${topY + rowH * (i + 1)}" stroke="#1c1c1c"/>`;
  }).join("\n");

  const title = opts.title || "Can AI run the lights?";
  const titleSize = opts.titleSize || 54;
  const kicker = opts.kicker || "LIGHTING BENCHMARK";
  const badge = opts.badge || String(board.suite || "").toUpperCase();
  const footerLeft = opts.footerLeft || "Blind side-by-side votes on the same bars of the same song";
  const footerRight = opts.footerRight || "luma.show/arena";

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}">
<defs>
<radialGradient id="glow" cx="1060" cy="20" r="380" gradientUnits="userSpaceOnUse" gradientTransform="translate(1060 20) scale(1 0.78) translate(-1060 -20)"><stop offset="0" stop-color="${EMBER}" stop-opacity="0.16"/><stop offset="1" stop-color="${EMBER}" stop-opacity="0"/></radialGradient>
<radialGradient id="halo"><stop offset="0" stop-color="${EMBER}" stop-opacity="0.6"/><stop offset="1" stop-color="${EMBER}" stop-opacity="0"/></radialGradient>
</defs>
<rect width="${W}" height="${H}" fill="#0e0e0e"/>
<rect width="${W}" height="${H}" fill="url(#glow)"/>
<text x="${PAD}" y="72" ${SERIF} font-size="30" fill="#fbfaf7">Luma <tspan font-style="italic" fill="#8c8c8c">Arena</tspan></text>
<text x="${PAD}" y="133" ${SERIF} font-size="${titleSize}" fill="#fbfaf7">${esc(title)}</text>
<text x="${W - PAD}" y="87" text-anchor="end" ${MONO} font-size="15" fill="#8c8c8c">${esc(kicker)} · <tspan fill="${EMBER}">${esc(badge)}</tspan></text>
<text x="${W - PAD}" y="112" text-anchor="end" ${MONO} font-size="15" fill="#8c8c8c">Elo · 90% interval</text>
${day ? `<text x="${W - PAD}" y="137" text-anchor="end" ${MONO} font-size="15" fill="#8c8c8c">updated ${esc(day)}</text>` : ""}
<line x1="${PAD}" y1="${topY}" x2="${W - PAD}" y2="${topY}" stroke="#272727"/>
${ticks.join("\n")}
${rows || `<text x="${PAD}" y="${topY + 30}" ${sans(20)} fill="#8c8c8c">No standings have been published yet.</text>`}
<text x="${PAD}" y="596" ${sans(15)} fill="#8c8c8c">${esc(footerLeft)}</text>
<text x="${W - PAD}" y="596" text-anchor="end" ${sans(15, 500)} fill="#fbfaf7">${esc(footerRight)}</text>
</svg>`;
}

let ready = null;
export async function ogPng(board, opts) {
  ready ??= initWasm(wasm);
  await ready;
  const svg = new Resvg(ogSvg(board, opts), { font: { fontBuffers: FONTS, loadSystemFonts: false, defaultFontFamily: "Inter" } });
  try { return svg.render().asPng(); } finally { svg.free(); }
}
