// 调度台服务器版：node scripts/dispatch-server.mjs [port] [board.json]
// GET /api/dispatch/board 返回 board JSON（Labs 连服务器同步）；
// POST /api/dispatch/board 接收 Labs 导出的 board 并保存。令牌：DISPATCH_TOKEN 环境变量。
import { createServer } from "node:http";
import { readFileSync, writeFileSync, existsSync } from "node:fs";
const port = Number(process.argv[2] || 18766);
const file = process.argv[3] || "dispatch-board.json";
const token = process.env.DISPATCH_TOKEN || "";
const empty = { workers: [], tasks: [], approvals: [], dailyReports: [], notifications: [], events: [] };
const load = () => { try { return existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : empty; } catch { return empty; } };
createServer((req, res) => {
  const send = (code, obj) => { res.writeHead(code, { "content-type": "application/json" }); res.end(JSON.stringify(obj)); };
  if (token && req.headers.authorization !== `Bearer ${token}`) return send(401, { error: "unauthorized" });
  if (!["/api/dispatch/board", "/api/board"].includes(req.url)) return send(404, { error: "not found" });
  if (req.method === "GET") return send(200, load());
  if (req.method === "POST") { let b = ""; req.on("data", c => b += c); req.on("end", () => { try { const j = JSON.parse(b); writeFileSync(file, JSON.stringify(j, null, 2)); send(200, { ok: true }); } catch (e) { send(400, { error: String(e) }); } }); return; }
  send(405, { error: "method" });
}).listen(port, () => console.log(`dispatch server http://127.0.0.1:${port}/api/dispatch/board file=${file}`));
