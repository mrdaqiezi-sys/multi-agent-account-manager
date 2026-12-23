// Click-to-view support for uploaded documents (Win / Mac / Android share
// this frontend). Pure client-side text extraction for Office Open XML
// (docx/xlsx/pptx), OpenDocument (odt/ods/odp), EPUB and RTF so an uploaded
// document can be opened and read in-app without a server round-trip.
// PDF rendering and plain-text handling stay in main.ts.

const MAX_PREVIEW_CHARS = 200_000;

export function docExtOf(name: string, mimeType?: string | null): string {
  const clean = (name || "").split(/[?#]/)[0].trim().toLowerCase();
  const dot = clean.lastIndexOf(".");
  if (dot >= 0 && dot < clean.length - 1) return clean.slice(dot + 1);
  const mime = (mimeType || "").toLowerCase();
  if (mime.includes("wordprocessingml")) return "docx";
  if (mime.includes("spreadsheetml")) return "xlsx";
  if (mime.includes("presentationml")) return "pptx";
  if (mime.includes("opendocument.text")) return "odt";
  if (mime.includes("opendocument.spreadsheet")) return "ods";
  if (mime.includes("opendocument.presentation")) return "odp";
  if (mime.includes("epub")) return "epub";
  if (mime.includes("rtf")) return "rtf";
  return "";
}

const ZIP_DOC_EXTS = new Set(["docx", "xlsx", "pptx", "odt", "ods", "odp", "epub"]);

export function isExtractableDoc(name: string, mimeType?: string | null): boolean {
  const ext = docExtOf(name, mimeType);
  return ZIP_DOC_EXTS.has(ext) || ext === "rtf";
}

// ---------- zip ----------
type ZipEntry = { name: string; method: number; compSize: number; localOffset: number };

function readZipEntries(bytes: Uint8Array): ZipEntry[] {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  // Find End Of Central Directory (scan last 64KB + comment).
  let eocd = -1;
  const minPos = Math.max(0, bytes.length - 22 - 65536);
  for (let i = bytes.length - 22; i >= minPos; i -= 1) {
    if (view.getUint32(i, true) === 0x06054b50) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) throw new Error("not_a_zip");
  const count = view.getUint16(eocd + 10, true);
  let pos = view.getUint32(eocd + 16, true);
  const decoder = new TextDecoder("utf-8");
  const entries: ZipEntry[] = [];
  for (let n = 0; n < count && pos + 46 <= bytes.length; n += 1) {
    if (view.getUint32(pos, true) !== 0x02014b50) break;
    const method = view.getUint16(pos + 10, true);
    const compSize = view.getUint32(pos + 20, true);
    const nameLen = view.getUint16(pos + 28, true);
    const extraLen = view.getUint16(pos + 30, true);
    const commentLen = view.getUint16(pos + 32, true);
    const localOffset = view.getUint32(pos + 42, true);
    const name = decoder.decode(bytes.subarray(pos + 46, pos + 46 + nameLen));
    entries.push({ name, method, compSize, localOffset });
    pos += 46 + nameLen + extraLen + commentLen;
  }
  return entries;
}

async function inflateRaw(data: Uint8Array): Promise<Uint8Array> {
  const DS = (globalThis as { DecompressionStream?: typeof DecompressionStream })
    .DecompressionStream;
  if (!DS) throw new Error("inflate_unsupported");
  const stream = new Blob([data as BlobPart]).stream().pipeThrough(new DS("deflate-raw"));
  const buf = await new Response(stream).arrayBuffer();
  return new Uint8Array(buf);
}

async function readZipEntryBytes(
  bytes: Uint8Array,
  entries: ZipEntry[],
  wanted: string
): Promise<Uint8Array | null> {
  const entry = entries.find((e) => e.name === wanted);
  if (!entry) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const pos = entry.localOffset;
  if (pos + 30 > bytes.length || view.getUint32(pos, true) !== 0x04034b50) return null;
  const nameLen = view.getUint16(pos + 26, true);
  const extraLen = view.getUint16(pos + 28, true);
  const start = pos + 30 + nameLen + extraLen;
  const comp = bytes.subarray(start, start + entry.compSize);
  if (entry.method === 0) return comp;
  if (entry.method === 8) return inflateRaw(comp);
  return null;
}

async function readZipEntryText(
  bytes: Uint8Array,
  entries: ZipEntry[],
  wanted: string
): Promise<string | null> {
  const raw = await readZipEntryBytes(bytes, entries, wanted);
  return raw ? new TextDecoder("utf-8").decode(raw) : null;
}

// ---------- xml helpers (regex based, no DOM dependency for testability) ----------
export function decodeXmlEntities(s: string): string {
  return s
    .replace(/&#x([0-9a-fA-F]+);/g, (_, h) => String.fromCodePoint(parseInt(h, 16)))
    .replace(/&#(\d+);/g, (_, d) => String.fromCodePoint(parseInt(d, 10)))
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&nbsp;/g, " ")
    .replace(/&amp;/g, "&");
}

function xmlTextRuns(xml: string, runTag: string): string {
  const re = new RegExp(`<${runTag}(?:\\s[^>]*)?>([\\s\\S]*?)</${runTag}>`, "g");
  const parts: string[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(xml)) !== null) parts.push(decodeXmlEntities(m[1]));
  return parts.join("");
}

function paragraphsFromXml(xml: string, paraTag: string, runTag: string): string[] {
  const re = new RegExp(`<${paraTag}(?:\\s[^>]*)?>([\\s\\S]*?)</${paraTag}>`, "g");
  const out: string[] = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(xml)) !== null) {
    const inner = m[1]
      .replace(/<w:tab[^>]*\/>/g, "\t")
      .replace(/<w:br[^>]*\/>/g, "\n")
      .replace(/<text:tab[^>]*\/>/g, "\t")
      .replace(/<text:line-break[^>]*\/>/g, "\n");
    out.push(xmlTextRuns(inner, runTag));
  }
  return out;
}

function docxText(xml: string): string {
  // Table cells become tab-joined within their row paragraph flow; keep it
  // simple: paragraphs in document order, empty ones collapsed.
  return paragraphsFromXml(xml, "w:p", "w:t").join("\n").replace(/\n{3,}/g, "\n\n").trim();
}

function pptxSlideText(xml: string): string {
  return paragraphsFromXml(xml, "a:p", "a:t")
    .map((s) => s.trim())
    .filter(Boolean)
    .join("\n");
}

function odtText(xml: string): string {
  const paras = [
    ...paragraphsFromXml(xml, "text:p", "text:span"),
    ...paragraphsFromXml(xml, "text:h", "text:span"),
  ];
  // text:span runs miss bare text nodes; fall back to tag stripping when thin.
  const joined = paras.join("\n").trim();
  if (joined.length >= 20) return joined.replace(/\n{3,}/g, "\n\n");
  return stripTagsToText(xml);
}

export function stripTagsToText(xml: string): string {
  return decodeXmlEntities(
    xml
      .replace(/<(script|style)[\s\S]*?<\/\1>/gi, " ")
      .replace(/<\/(p|div|h[1-6]|li|tr|text:p|text:h)>/gi, "\n")
      .replace(/<br[^>]*>/gi, "\n")
      .replace(/<[^>]+>/g, "")
  )
    .split("\n")
    .map((s) => s.replace(/[ \t]+/g, " ").trim())
    .filter(Boolean)
    .join("\n");
}

function xlsxText(sharedXml: string | null, sheetXmls: Array<{ name: string; xml: string }>): string {
  const shared: string[] = [];
  if (sharedXml) {
    const re = /<si>([\s\S]*?)<\/si>/g;
    let m: RegExpExecArray | null;
    while ((m = re.exec(sharedXml)) !== null) shared.push(xmlTextRuns(m[1], "t"));
  }
  const blocks: string[] = [];
  for (const sheet of sheetXmls) {
    const rows: string[] = [];
    const rowRe = /<row(?:\s[^>]*)?>([\s\S]*?)<\/row>/g;
    let rm: RegExpExecArray | null;
    while ((rm = rowRe.exec(sheet.xml)) !== null) {
      const cells: string[] = [];
      const cellRe = /<c(\s[^>]*)?>([\s\S]*?)<\/c>|<c(\s[^>]*)?\/>/g;
      let cm: RegExpExecArray | null;
      while ((cm = cellRe.exec(rm[1])) !== null) {
        const attrs = cm[1] || cm[3] || "";
        const inner = cm[2] || "";
        const type = /\bt="([^"]+)"/.exec(attrs)?.[1] || "";
        let value = "";
        if (type === "s") {
          const idx = Number(/<v>([\s\S]*?)<\/v>/.exec(inner)?.[1] ?? -1);
          value = shared[idx] ?? "";
        } else if (type === "inlineStr") {
          value = xmlTextRuns(inner, "t");
        } else {
          value = decodeXmlEntities(/<v>([\s\S]*?)<\/v>/.exec(inner)?.[1] ?? "");
        }
        cells.push(value);
      }
      while (cells.length && cells[cells.length - 1] === "") cells.pop();
      if (cells.some((c) => c !== "")) rows.push(cells.join("\t"));
      if (rows.length >= 2000) break;
    }
    if (rows.length) blocks.push(`【${sheet.name}】\n${rows.join("\n")}`);
  }
  return blocks.join("\n\n");
}

export function rtfToText(rtf: string): string {
  let s = rtf;
  s = s.replace(/\\'([0-9a-fA-F]{2})/g, (_, h) =>
    String.fromCharCode(parseInt(h, 16))
  );
  s = s.replace(/\\u(-?\d+)\??/g, (_, d) => {
    const code = parseInt(d, 10);
    return String.fromCharCode(code < 0 ? code + 65536 : code);
  });
  s = s
    .replace(/\\par[d]?\b/g, "\n")
    .replace(/\\tab\b/g, "\t")
    .replace(/\\line\b/g, "\n")
    .replace(/\{\\\*[^}]*\}/g, "")
    .replace(/\\[a-zA-Z]+-?\d* ?/g, "")
    .replace(/[{}]/g, "");
  return s
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .join("\n");
}

/** Extract readable text from an uploaded document. Returns "" when the
 *  format has no extractable text (caller shows the save-to-open hint). */
export async function extractDocText(
  name: string,
  mimeType: string | null | undefined,
  bytes: Uint8Array
): Promise<string> {
  const ext = docExtOf(name, mimeType);
  let text = "";
  if (ext === "rtf") {
    text = rtfToText(new TextDecoder("utf-8", { fatal: false }).decode(bytes));
  } else if (ZIP_DOC_EXTS.has(ext)) {
    const entries = readZipEntries(bytes);
    if (ext === "docx") {
      const xml = await readZipEntryText(bytes, entries, "word/document.xml");
      text = xml ? docxText(xml) : "";
    } else if (ext === "xlsx") {
      const shared = await readZipEntryText(bytes, entries, "xl/sharedStrings.xml");
      const sheetNames = entries
        .map((e) => e.name)
        .filter((n) => /^xl\/worksheets\/sheet\d+\.xml$/.test(n))
        .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
        .slice(0, 20);
      const sheets: Array<{ name: string; xml: string }> = [];
      for (const [i, n] of sheetNames.entries()) {
        const xml = await readZipEntryText(bytes, entries, n);
        if (xml) sheets.push({ name: `工作表 ${i + 1}`, xml });
      }
      text = xlsxText(shared, sheets);
    } else if (ext === "pptx") {
      const slideNames = entries
        .map((e) => e.name)
        .filter((n) => /^ppt\/slides\/slide\d+\.xml$/.test(n))
        .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
        .slice(0, 200);
      const parts: string[] = [];
      for (const [i, n] of slideNames.entries()) {
        const xml = await readZipEntryText(bytes, entries, n);
        const slide = xml ? pptxSlideText(xml) : "";
        if (slide) parts.push(`--- 第 ${i + 1} 页 ---\n${slide}`);
      }
      text = parts.join("\n\n");
    } else if (ext === "epub") {
      const chapters = entries
        .map((e) => e.name)
        .filter((n) => /\.(x?html?|xml)$/i.test(n) && !/container\.xml|content\.opf|toc\.ncx$/i.test(n))
        .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }))
        .slice(0, 100);
      const parts: string[] = [];
      for (const n of chapters) {
        const xml = await readZipEntryText(bytes, entries, n);
        if (xml) {
          const t = stripTagsToText(xml);
          if (t) parts.push(t);
        }
        if (parts.join("\n").length > MAX_PREVIEW_CHARS) break;
      }
      text = parts.join("\n\n");
    } else {
      // odt / ods / odp
      const xml = await readZipEntryText(bytes, entries, "content.xml");
      text = xml ? odtText(xml) : "";
    }
  }
  return text.slice(0, MAX_PREVIEW_CHARS).trim();
}

// ---------- rendered preview (safe generated HTML, all text escaped) ----------
export function escapeDocHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

let docImageUrls: string[] = [];
export function revokeDocPreviewImages(): void {
  for (const u of docImageUrls) {
    try { URL.revokeObjectURL(u); } catch { /* noop */ }
  }
  docImageUrls = [];
}

function imageMimeOf(path: string): string {
  const ext = path.split(".").pop()?.toLowerCase() || "";
  const map: Record<string, string> = {
    png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif",
    webp: "image/webp", bmp: "image/bmp", svg: "image/svg+xml",
  };
  return map[ext] || "";
}

async function zipImageUrls(
  bytes: Uint8Array,
  entries: ZipEntry[],
  prefix: string
): Promise<Map<string, string>> {
  const out = new Map<string, string>();
  if (typeof URL === "undefined" || typeof URL.createObjectURL !== "function") return out;
  revokeDocPreviewImages();
  let total = 0;
  for (const e of entries) {
    if (!e.name.startsWith(prefix)) continue;
    const mime = imageMimeOf(e.name);
    if (!mime || e.compSize > 8 * 1024 * 1024 || total > 24 * 1024 * 1024) continue;
    const raw = await readZipEntryBytes(bytes, entries, e.name).catch(() => null);
    if (!raw) continue;
    total += raw.length;
    const url = URL.createObjectURL(new Blob([raw as BlobPart], { type: mime }));
    docImageUrls.push(url);
    out.set(e.name, url);
    if (out.size >= 30) break;
  }
  return out;
}

function docxRunsHtml(paraXml: string, relImages: Map<string, string>): string {
  let html = "";
  const tokenRe = /<w:r(?:\s[^>]*)?>([\s\S]*?)<\/w:r>|<a:blip[^>]*r:embed="([^"]+)"[^>]*\/>/g;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(paraXml)) !== null) {
    if (m[2]) {
      const url = relImages.get(m[2]);
      if (url) html += `<img class="doc-preview-img" src="${escapeDocHtml(url)}" alt="" />`;
      continue;
    }
    const run = m[1] || "";
    if (/<a:blip[^>]*r:embed="([^"]+)"/.test(run)) {
      const id = /<a:blip[^>]*r:embed="([^"]+)"/.exec(run)?.[1] || "";
      const url = relImages.get(id);
      if (url) html += `<img class="doc-preview-img" src="${escapeDocHtml(url)}" alt="" />`;
    }
    let text = xmlTextRuns(run, "w:t");
    if (/<w:tab[^>]*\/>/.test(run)) text += "\t";
    if (/<w:br[^>]*\/>/.test(run)) text += "\n";
    if (!text) continue;
    let piece = escapeDocHtml(text).replace(/\n/g, "<br/>");
    const rPr = /<w:rPr>([\s\S]*?)<\/w:rPr>/.exec(run)?.[1] || "";
    if (/<w:b(?:\s[^>]*)?\/>/.test(rPr) && !/<w:b w:val="(?:0|false)"/.test(rPr)) piece = `<strong>${piece}</strong>`;
    if (/<w:i(?:\s[^>]*)?\/>/.test(rPr) && !/<w:i w:val="(?:0|false)"/.test(rPr)) piece = `<em>${piece}</em>`;
    if (/<w:u\s/.test(rPr)) piece = `<u>${piece}</u>`;
    html += piece;
  }
  return html;
}

function docxParagraphHtml(paraXml: string, relImages: Map<string, string>): string {
  const style = /<w:pStyle w:val="([^"]+)"/.exec(paraXml)?.[1] || "";
  const inner = docxRunsHtml(paraXml, relImages);
  if (!inner.trim()) return "";
  const heading = /^(?:Heading|标题)\s*([1-6])$/i.exec(style) || /^Heading([1-6])$/i.exec(style);
  if (heading) return `<h${heading[1]}>${inner}</h${heading[1]}>`;
  if (/^(?:Title|标题)$/i.test(style)) return `<h1>${inner}</h1>`;
  if (/List|列表/i.test(style)) return `<li>${inner}</li>`;
  return `<p>${inner}</p>`;
}

function docxTableHtml(tblXml: string, relImages: Map<string, string>): string {
  const rows: string[] = [];
  const rowRe = /<w:tr(?:\s[^>]*)?>([\s\S]*?)<\/w:tr>/g;
  let rm: RegExpExecArray | null;
  while ((rm = rowRe.exec(tblXml)) !== null) {
    const cells: string[] = [];
    const cellRe = /<w:tc(?:\s[^>]*)?>([\s\S]*?)<\/w:tc>/g;
    let cm: RegExpExecArray | null;
    while ((cm = cellRe.exec(rm[1])) !== null) {
      const paras = paragraphsFromXml(cm[1], "w:p", "w:t");
      // Re-render with formatting per paragraph.
      const paraRe = /<w:p(?:\s[^>]*)?>([\s\S]*?)<\/w:p>/g;
      const parts: string[] = [];
      let pm: RegExpExecArray | null;
      while ((pm = paraRe.exec(cm[1])) !== null) parts.push(docxRunsHtml(pm[0], relImages));
      cells.push(`<td>${parts.filter(Boolean).join("<br/>") || escapeDocHtml(paras.join(" "))}</td>`);
    }
    if (cells.length) rows.push(`<tr>${cells.join("")}</tr>`);
    if (rows.length >= 500) break;
  }
  return rows.length ? `<div class="doc-preview-table-wrap"><table>${rows.join("")}</table></div>` : "";
}

async function docxHtml(bytes: Uint8Array, entries: ZipEntry[]): Promise<string> {
  const xml = await readZipEntryText(bytes, entries, "word/document.xml");
  if (!xml) return "";
  const images = await zipImageUrls(bytes, entries, "word/media/");
  const relImages = new Map<string, string>();
  const rels = await readZipEntryText(bytes, entries, "word/_rels/document.xml.rels");
  if (rels) {
    const relRe = /<Relationship[^>]*Id="([^"]+)"[^>]*Target="([^"]+)"[^>]*\/>/g;
    let m: RegExpExecArray | null;
    while ((m = relRe.exec(rels)) !== null) {
      const target = m[2].replace(/^\//, "").replace(/^word\//, "");
      const url = images.get(`word/${target}`) || images.get(target);
      if (url) relImages.set(m[1], url);
    }
  }
  const body = /<w:body>([\s\S]*?)<\/w:body>/.exec(xml)?.[1] || xml;
  const parts: string[] = [];
  // Walk top-level tables and paragraphs in document order.
  const tokenRe = /<w:tbl(?:\s[^>]*)?>[\s\S]*?<\/w:tbl>|<w:p(?:\s[^>]*)?>[\s\S]*?<\/w:p>/g;
  let m: RegExpExecArray | null;
  let inList = false;
  while ((m = tokenRe.exec(body)) !== null) {
    const tok = m[0];
    if (tok.startsWith("<w:tbl")) {
      if (inList) { parts.push("</ul>"); inList = false; }
      parts.push(docxTableHtml(tok, relImages));
      continue;
    }
    const html = docxParagraphHtml(tok, relImages);
    if (!html) continue;
    if (html.startsWith("<li>")) {
      if (!inList) { parts.push("<ul>"); inList = true; }
      parts.push(html);
    } else {
      if (inList) { parts.push("</ul>"); inList = false; }
      parts.push(html);
    }
    if (parts.join("").length > 600_000) break;
  }
  if (inList) parts.push("</ul>");
  return parts.join("");
}

function tableHtmlFromRows(rows: string[][], caption?: string): string {
  if (!rows.length) return "";
  const head = rows[0].map((c) => `<th>${escapeDocHtml(c)}</th>`).join("");
  const body = rows.slice(1).map(
    (r) => `<tr>${r.map((c) => `<td>${escapeDocHtml(c)}</td>`).join("")}</tr>`
  ).join("");
  return `${caption ? `<h3>${escapeDocHtml(caption)}</h3>` : ""}<div class="doc-preview-table-wrap"><table><thead><tr>${head}</tr></thead><tbody>${body}</tbody></table></div>`;
}

async function xlsxHtml(bytes: Uint8Array, entries: ZipEntry[]): Promise<string> {
  const sharedXml = await readZipEntryText(bytes, entries, "xl/sharedStrings.xml");
  const shared: string[] = [];
  if (sharedXml) {
    const re = /<si>([\s\S]*?)<\/si>/g;
    let m: RegExpExecArray | null;
    while ((m = re.exec(sharedXml)) !== null) shared.push(xmlTextRuns(m[1], "t"));
  }
  const sheetNames = entries.map((e) => e.name)
    .filter((n) => /^xl\/worksheets\/sheet\d+\.xml$/.test(n))
    .sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).slice(0, 20);
  const parts: string[] = [];
  for (const [i, n] of sheetNames.entries()) {
    const xml = await readZipEntryText(bytes, entries, n);
    if (!xml) continue;
    const rows: string[][] = [];
    const rowRe = /<row(?:\s[^>]*)?>([\s\S]*?)<\/row>/g;
    let rm: RegExpExecArray | null;
    while ((rm = rowRe.exec(xml)) !== null) {
      const cells: string[] = [];
      const cellRe = /<c(\s[^>]*)?>([\s\S]*?)<\/c>|<c(\s[^>]*)?\/>/g;
      let cm: RegExpExecArray | null;
      while ((cm = cellRe.exec(rm[1])) !== null) {
        const attrs = cm[1] || cm[3] || "";
        const inner = cm[2] || "";
        const type = /\bt="([^"]+)"/.exec(attrs)?.[1] || "";
        let value = "";
        if (type === "s") value = shared[Number(/<v>([\s\S]*?)<\/v>/.exec(inner)?.[1] ?? -1)] ?? "";
        else if (type === "inlineStr") value = xmlTextRuns(inner, "t");
        else value = decodeXmlEntities(/<v>([\s\S]*?)<\/v>/.exec(inner)?.[1] ?? "");
        cells.push(value);
      }
      while (cells.length && cells[cells.length - 1] === "") cells.pop();
      if (cells.some((c) => c !== "")) rows.push(cells);
      if (rows.length >= 1000) break;
    }
    parts.push(tableHtmlFromRows(rows, `工作表 ${i + 1}`));
  }
  return parts.join("");
}

async function pptxHtml(bytes: Uint8Array, entries: ZipEntry[]): Promise<string> {
  const slideNames = entries.map((e) => e.name)
    .filter((n) => /^ppt\/slides\/slide\d+\.xml$/.test(n))
    .sort((a, b) => a.localeCompare(b, undefined, { numeric: true })).slice(0, 200);
  const parts: string[] = [];
  for (const [i, n] of slideNames.entries()) {
    const xml = await readZipEntryText(bytes, entries, n);
    if (!xml) continue;
    const paras = paragraphsFromXml(xml, "a:p", "a:t").map((s) => s.trim()).filter(Boolean);
    if (!paras.length) continue;
    const [title, ...rest] = paras;
    parts.push(
      `<section class="doc-preview-slide"><div class="doc-preview-slide-num">${i + 1} / ${slideNames.length}</div>` +
      `<h3>${escapeDocHtml(title)}</h3>${rest.map((p) => `<p>${escapeDocHtml(p)}</p>`).join("")}</section>`
    );
  }
  return parts.join("");
}

export function markdownToHtml(md: string): string {
  const lines = md.slice(0, MAX_PREVIEW_CHARS).split(/\r?\n/);
  const out: string[] = [];
  let inCode = false;
  let inList = false;
  const inline = (s: string) => escapeDocHtml(s)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[^*])\*([^*\n]+)\*/g, "$1<em>$2</em>");
  for (const line of lines) {
    if (/^```/.test(line)) {
      out.push(inCode ? "</code></pre>" : "<pre><code>");
      inCode = !inCode;
      continue;
    }
    if (inCode) { out.push(`${escapeDocHtml(line)}\n`); continue; }
    const h = /^(#{1,6})\s+(.*)$/.exec(line);
    const li = /^\s*[-*+]\s+(.*)$/.exec(line);
    const oli = /^\s*\d+[.)]\s+(.*)$/.exec(line);
    if (li || oli) {
      if (!inList) { out.push("<ul>"); inList = true; }
      out.push(`<li>${inline((li || oli)![1])}</li>`);
      continue;
    }
    if (inList) { out.push("</ul>"); inList = false; }
    if (h) out.push(`<h${h[1].length}>${inline(h[2])}</h${h[1].length}>`);
    else if (/^\s*(-{3,}|\*{3,})\s*$/.test(line)) out.push("<hr/>");
    else if (/^\s*>\s?/.test(line)) out.push(`<blockquote>${inline(line.replace(/^\s*>\s?/, ""))}</blockquote>`);
    else if (line.trim()) out.push(`<p>${inline(line)}</p>`);
  }
  if (inList) out.push("</ul>");
  if (inCode) out.push("</code></pre>");
  return out.join("");
}

export function csvToHtml(csv: string): string {
  const rows: string[][] = [];
  for (const line of csv.slice(0, MAX_PREVIEW_CHARS).split(/\r?\n/)) {
    if (!line.trim()) continue;
    const cells: string[] = [];
    let cur = "";
    let quoted = false;
    for (let i = 0; i < line.length; i += 1) {
      const ch = line[i];
      if (quoted) {
        if (ch === '"' && line[i + 1] === '"') { cur += '"'; i += 1; }
        else if (ch === '"') quoted = false;
        else cur += ch;
      } else if (ch === '"') quoted = true;
      else if (ch === "," || ch === "\t") { cells.push(cur); cur = ""; }
      else cur += ch;
    }
    cells.push(cur);
    rows.push(cells);
    if (rows.length >= 1000) break;
  }
  return tableHtmlFromRows(rows);
}

/** Rendered HTML preview for an uploaded document; "" when unsupported. */
export async function renderDocHtml(
  name: string,
  mimeType: string | null | undefined,
  bytes: Uint8Array
): Promise<string> {
  const ext = docExtOf(name, mimeType);
  if (ext === "md" || ext === "markdown") {
    return markdownToHtml(new TextDecoder("utf-8", { fatal: false }).decode(bytes));
  }
  if (ext === "csv" || ext === "tsv") {
    return csvToHtml(new TextDecoder("utf-8", { fatal: false }).decode(bytes));
  }
  if (!ZIP_DOC_EXTS.has(ext)) return "";
  const entries = readZipEntries(bytes);
  if (ext === "docx") return docxHtml(bytes, entries);
  if (ext === "xlsx") return xlsxHtml(bytes, entries);
  if (ext === "pptx") return pptxHtml(bytes, entries);
  const text = await extractDocText(name, mimeType, bytes);
  return text ? text.split(/\n{2,}/).map((p) => `<p>${escapeDocHtml(p).replace(/\n/g, "<br/>")}</p>`).join("") : "";
}
