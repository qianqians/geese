import { spawn, spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import type { ExtensionAPI, ExtensionFactory } from "@mariozechner/pi-coding-agent";
import { Type } from "@sinclair/typebox";
import { GEESE_ENGINE_PROMPT } from "./geese-prompt.js";

export interface DevWindowState {
  pid: number;
  cwd: string;
  argv: string[];
  kind: string;
  started_at: number;
  alive: boolean;
}

export interface ProjectInfoResult {
  root: string;
  projectConfigPath: string;
  projectName: string;
  configuredScene: string;
  gameType: string;
  scenes: string[];
  materials: string[];
  models: string[];
  scripts: string[];
  devWindow: DevWindowState | null;
}

export interface ValidationIssue {
  file: string;
  level: "error" | "warning";
  message: string;
}

export interface ValidationReport {
  ok: boolean;
  checkedFiles: string[];
  issues: ValidationIssue[];
}

export interface ReloadResult {
  ok: boolean;
  previousPid: number | null;
  newPid: number | null;
  kind: string | null;
  message: string;
}

const VALID_OBJECT_TYPES = new Set(["plane", "cube", "sphere", "cylinder"]);
const VALID_ALPHA_MODES = new Set(["Opaque", "Mask", "Blend"]);

export function isProcessAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) {
    return false;
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (err: any) {
    return err?.code === "EPERM";
  }
}

function toPosixRelative(rootDir: string, fullPath: string): string {
  return relative(rootDir, fullPath).replace(/\\/g, "/");
}

function walkFiles(
  baseDir: string,
  rootDir: string,
  predicate: (name: string) => boolean,
  maxDepth = 8
): string[] {
  if (!existsSync(baseDir)) {
    return [];
  }
  const results: string[] = [];
  function visit(currentDir: string, depth: number) {
    if (depth > maxDepth) return;
    let entries;
    try {
      entries = readdirSync(currentDir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (entry.name.startsWith(".")) continue;
      const full = join(currentDir, entry.name);
      if (entry.isDirectory()) {
        visit(full, depth + 1);
      } else if (entry.isFile() && predicate(entry.name)) {
        results.push(toPosixRelative(rootDir, full));
      }
    }
  }
  visit(baseDir, 0);
  return results.sort();
}

export function parseProjectToml(tomlText: string): {
  name: string;
  scene: string;
  gameType: string;
} {
  let currentSection = "";
  let name = "";
  let scene = "assets/scenes/default.scene.json";
  let gameType = "scene";

  for (const rawLine of tomlText.split(/\r?\n/)) {
    const line = rawLine.replace(/#.*$/, "").trim();
    if (!line) continue;
    const sectionMatch = line.match(/^\[([^\]]+)\]$/);
    if (sectionMatch) {
      currentSection = sectionMatch[1].trim();
      continue;
    }
    const kvMatch = line.match(/^([A-Za-z0-9_.-]+)\s*=\s*"([^"]*)"$/);
    if (!kvMatch) continue;
    const [, key, value] = kvMatch;
    if (currentSection === "project") {
      if (key === "name" && value.trim()) name = value.trim();
      if (key === "scene" && value.trim()) scene = value.trim();
    } else if (currentSection === "game") {
      if (key === "type" && value.trim()) gameType = value.trim().toLowerCase();
    }
  }

  return { name, scene, gameType };
}

export function readDevState(rootDir: string): DevWindowState | null {
  const devPath = join(rootDir, ".geese", "dev.json");
  if (!existsSync(devPath)) {
    return null;
  }
  try {
    const raw = JSON.parse(readFileSync(devPath, "utf-8"));
    if (typeof raw?.pid !== "number") return null;
    return {
      pid: raw.pid,
      cwd: String(raw.cwd ?? rootDir),
      argv: Array.isArray(raw.argv) ? raw.argv.map(String) : [],
      kind: String(raw.kind ?? "scene"),
      started_at: Number(raw.started_at ?? 0),
      alive: isProcessAlive(raw.pid),
    };
  } catch {
    return null;
  }
}

export function collectProjectInfo(rootDir: string): ProjectInfoResult {
  const projectConfigPath = join(rootDir, "config", "project.toml");
  let projectName = "";
  let configuredScene = "assets/scenes/default.scene.json";
  let gameType = "scene";

  if (existsSync(projectConfigPath)) {
    try {
      const parsed = parseProjectToml(readFileSync(projectConfigPath, "utf-8"));
      projectName = parsed.name;
      configuredScene = parsed.scene;
      gameType = parsed.gameType;
    } catch {
      // Fallback to defaults if config cannot be read
    }
  }

  return {
    root: rootDir,
    projectConfigPath: "config/project.toml",
    projectName: projectName || "unnamed",
    configuredScene,
    gameType,
    scenes: walkFiles(join(rootDir, "assets", "scenes"), rootDir, (n) =>
      n.endsWith(".scene.json")
    ),
    materials: walkFiles(join(rootDir, "assets", "materials"), rootDir, (n) =>
      n.endsWith(".material.json")
    ),
    models: walkFiles(
      join(rootDir, "assets", "models"),
      rootDir,
      (n) => n.toLowerCase().endsWith(".gltf") || n.toLowerCase().endsWith(".glb")
    ),
    scripts: walkFiles(join(rootDir, "scripts"), rootDir, (n) => n.endsWith(".py")),
    devWindow: readDevState(rootDir),
  };
}

function isVecN(value: unknown, length: number): boolean {
  return (
    Array.isArray(value) &&
    value.length === length &&
    value.every((v) => typeof v === "number" && Number.isFinite(v))
  );
}

function validateScriptBindings(
  rootDir: string,
  relFile: string,
  ownerLabel: string,
  scripts: unknown,
  issues: ValidationIssue[]
) {
  if (scripts === undefined) return;
  if (!Array.isArray(scripts)) {
    issues.push({
      file: relFile,
      level: "error",
      message: `${ownerLabel}.script 必须是数组`,
    });
    return;
  }
  scripts.forEach((entry, idx) => {
    const label = `${ownerLabel}.script[${idx}]`;
    if (!entry || typeof entry !== "object") {
      issues.push({ file: relFile, level: "error", message: `${label} 必须是对象` });
      return;
    }
    const scriptObj = entry as Record<string, unknown>;
    const scriptPath = scriptObj.path;
    const className = scriptObj.class;
    if (typeof scriptPath !== "string" || !scriptPath.trim()) {
      issues.push({ file: relFile, level: "error", message: `${label}.path 必须是非空字符串` });
      return;
    }
    if (typeof className !== "string" || !className.trim()) {
      issues.push({ file: relFile, level: "error", message: `${label}.class 必须是非空字符串` });
      return;
    }
    const resolvedScript = isAbsolute(scriptPath) ? scriptPath : resolve(rootDir, scriptPath);
    if (!existsSync(resolvedScript) || !statSync(resolvedScript).isFile()) {
      issues.push({
        file: relFile,
        level: "error",
        message: `${label} 引用的脚本文件不存在：${scriptPath}`,
      });
      return;
    }
    try {
      const pySource = readFileSync(resolvedScript, "utf-8");
      const classRegex = new RegExp(`^\\s*class\\s+${className.trim()}\\b`, "m");
      if (!classRegex.test(pySource)) {
        issues.push({
          file: relFile,
          level: "error",
          message: `${label} 在 ${scriptPath} 中未找到类定义 \`class ${className.trim()}\``,
        });
      }
    } catch {
      // Ignore read errors beyond existence check
    }
  });
}

function validateSceneFile(rootDir: string, fullPath: string, issues: ValidationIssue[]) {
  const relFile = toPosixRelative(rootDir, fullPath);
  let data: any;
  try {
    data = JSON.parse(readFileSync(fullPath, "utf-8"));
  } catch (err: any) {
    issues.push({
      file: relFile,
      level: "error",
      message: `JSON 解析失败：${err?.message ?? String(err)}`,
    });
    return;
  }

  if (!data || typeof data !== "object" || Array.isArray(data)) {
    issues.push({ file: relFile, level: "error", message: "场景根节点必须是 JSON 对象" });
    return;
  }

  if (typeof data.version !== "string" || !data.version.trim()) {
    issues.push({ file: relFile, level: "error", message: "缺少必填字符串字段 `version`" });
  }
  if (typeof data.name !== "string" || !data.name.trim()) {
    issues.push({ file: relFile, level: "error", message: "缺少必填字符串字段 `name`" });
  }

  if (data.objects !== undefined) {
    if (!Array.isArray(data.objects)) {
      issues.push({ file: relFile, level: "error", message: "`objects` 必须是数组" });
    } else {
      data.objects.forEach((obj: any, idx: number) => {
        const label = `objects[${idx}]`;
        if (!obj || typeof obj !== "object") {
          issues.push({ file: relFile, level: "error", message: `${label} 必须是对象` });
          return;
        }
        if (typeof obj.object_type !== "string" || !VALID_OBJECT_TYPES.has(obj.object_type)) {
          issues.push({
            file: relFile,
            level: "error",
            message: `${label}.object_type 无效（期望 plane/cube/sphere/cylinder，实际为 ${JSON.stringify(obj.object_type)}）`,
          });
        }
        if (!isVecN(obj.position, 3)) {
          issues.push({
            file: relFile,
            level: "error",
            message: `${label}.position 必须是长度为 3 的数值数组 [x, y, z]`,
          });
        }
        if (obj.scale !== undefined && !isVecN(obj.scale, 3)) {
          issues.push({
            file: relFile,
            level: "error",
            message: `${label}.scale 必须是长度为 3 的数值数组 [x, y, z]`,
          });
        }
        if (obj.color !== undefined && !isVecN(obj.color, 3)) {
          issues.push({
            file: relFile,
            level: "error",
            message: `${label}.color 必须是长度为 3 的数值数组 [r, g, b]`,
          });
        }
        validateScriptBindings(rootDir, relFile, label, obj.script, issues);
      });
    }
  }

  if (data.models !== undefined) {
    if (!Array.isArray(data.models)) {
      issues.push({ file: relFile, level: "error", message: "`models` 必须是数组" });
    } else {
      const sceneDir = dirname(fullPath);
      data.models.forEach((model: any, idx: number) => {
        const label = `models[${idx}]`;
        if (!model || typeof model !== "object") {
          issues.push({ file: relFile, level: "error", message: `${label} 必须是对象` });
          return;
        }
        if (typeof model.id !== "string" || !model.id.trim()) {
          issues.push({ file: relFile, level: "error", message: `${label}.id 必须是非空字符串` });
        }
        if (typeof model.path !== "string" || !model.path.trim()) {
          issues.push({ file: relFile, level: "error", message: `${label}.path 必须是非空字符串` });
        } else {
          const fromRoot = isAbsolute(model.path) ? model.path : resolve(rootDir, model.path);
          const fromScene = isAbsolute(model.path) ? model.path : resolve(sceneDir, model.path);
          if (!existsSync(fromRoot) && !existsSync(fromScene)) {
            issues.push({
              file: relFile,
              level: "error",
              message: `${label}.path 引用的模型文件不存在：${model.path}`,
            });
          }
        }
        validateScriptBindings(rootDir, relFile, label, model.script, issues);
      });
    }
  }
}

function validateMaterialFile(rootDir: string, fullPath: string, issues: ValidationIssue[]) {
  const relFile = toPosixRelative(rootDir, fullPath);
  let data: any;
  try {
    data = JSON.parse(readFileSync(fullPath, "utf-8"));
  } catch (err: any) {
    issues.push({
      file: relFile,
      level: "error",
      message: `JSON 解析失败：${err?.message ?? String(err)}`,
    });
    return;
  }

  if (!data || typeof data !== "object" || Array.isArray(data)) {
    issues.push({ file: relFile, level: "error", message: "材质根节点必须是 JSON 对象" });
    return;
  }
  if (typeof data.name !== "string" || !data.name.trim()) {
    issues.push({ file: relFile, level: "error", message: "缺少必填字符串字段 `name`" });
  }
  if (data.base_color !== undefined && !isVecN(data.base_color, 4)) {
    issues.push({
      file: relFile,
      level: "error",
      message: "`base_color` 必须是长度为 4 的数值数组 [r, g, b, a]",
    });
  }
  if (data.emissive !== undefined && !isVecN(data.emissive, 3)) {
    issues.push({
      file: relFile,
      level: "error",
      message: "`emissive` 必须是长度为 3 的数值数组 [r, g, b]",
    });
  }
  if (
    data.alpha !== undefined &&
    (!data.alpha || typeof data.alpha !== "object" || !VALID_ALPHA_MODES.has(data.alpha.mode))
  ) {
    issues.push({
      file: relFile,
      level: "error",
      message: "`alpha.mode` 必须是 Opaque、Mask 或 Blend",
    });
  }
}

export function validateProjectAssets(
  rootDir: string,
  targetRelativePath?: string
): ValidationReport {
  const issues: ValidationIssue[] = [];
  const checkedFiles: string[] = [];

  const targets: string[] = [];
  if (targetRelativePath && targetRelativePath.trim()) {
    const full = isAbsolute(targetRelativePath)
      ? targetRelativePath
      : resolve(rootDir, targetRelativePath);
    if (!existsSync(full)) {
      return {
        ok: false,
        checkedFiles: [targetRelativePath],
        issues: [{ file: targetRelativePath, level: "error", message: "文件不存在" }],
      };
    }
    targets.push(full);
  } else {
    const info = collectProjectInfo(rootDir);
    for (const scene of info.scenes) {
      targets.push(resolve(rootDir, scene));
    }
    for (const mat of info.materials) {
      targets.push(resolve(rootDir, mat));
    }
  }

  for (const fullPath of targets) {
    const rel = toPosixRelative(rootDir, fullPath);
    checkedFiles.push(rel);
    if (rel.endsWith(".material.json")) {
      validateMaterialFile(rootDir, fullPath, issues);
    } else {
      validateSceneFile(rootDir, fullPath, issues);
    }
  }

  return {
    ok: issues.every((i) => i.level !== "error"),
    checkedFiles,
    issues,
  };
}

export type DangerDecision = "allow" | "confirm" | "deny";

export interface DangerVerdict {
  decision: DangerDecision;
  rule: string;
  reason: string;
  summary: string;
}

const WORKTREE_FILE_TOOLS = new Set(["read", "write", "edit", "find", "grep", "ls"]);
const PASS_TOOL_NAMES = new Set([
  "geese_project_info",
  "geese_validate_scene",
  "geese_reload",
]);

function isInsideWorktree(rootDir: string, targetPath: string): { inside: boolean; rel: string } {
  const rootAbs = resolve(rootDir);
  const targetAbs = resolve(rootAbs, targetPath);
  let rootReal = rootAbs;
  let targetReal = targetAbs;
  try {
    rootReal = realpathSync(rootAbs);
  } catch {
    // 根目录不存在时退回未解析路径
  }
  try {
    targetReal = realpathSync(targetAbs);
  } catch {
    // 目标还不存在（如 write 新文件）时用解析后的路径
  }
  const rel = relative(rootReal, targetReal);
  const inside = rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
  return { inside, rel: rel.replace(/\\/g, "/") };
}

function tokenizeCommand(command: string): string[] {
  const tokens: string[] = [];
  const re = /"([^"]*)"|'([^']*)'|([^\s]+)/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(command)) !== null) {
    const token = match[1] ?? match[2] ?? match[3] ?? "";
    if (token) tokens.push(token);
  }
  return tokens;
}

/** 找出命令里指向隔离工作区之外的绝对路径或 `..` 路径；没有则返回 null。 */
function findOutsidePath(command: string, worktreeRoot: string): string | null {
  for (const token of tokenizeCommand(command)) {
    if (!token || token.startsWith("-")) continue;
    const stripped = token.replace(/[),]+$/, "");
    if (!stripped) continue;
    // Windows 命令开关（如 taskkill /F /PID）不是路径。
    if (/^\/[A-Za-z?]{1,4}$/.test(stripped)) continue;
    if (stripped === "~" || stripped.startsWith("~/") || stripped.startsWith("~\\")) {
      return stripped;
    }
    const looksAbsolute = /^[A-Za-z]:[\\/]/.test(stripped) || /^[\\/]/.test(stripped);
    const hasParent = stripped.split(/[\\/]/).includes("..");
    if (!looksAbsolute && !hasParent) continue;
    if (!isInsideWorktree(worktreeRoot, stripped).inside) {
      return stripped;
    }
  }
  return null;
}

function isWhitelistedReadOnly(command: string): boolean {
  if (/[|&;<>`\n\r]/.test(command) || command.includes("$(")) return false;
  const tokens = command.trim().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return false;
  const bin = tokens[0].replace(/\\.exe$/i, "").toLowerCase();
  const rest = tokens.slice(1);
  const simpleList = new Set(["pwd", "ls", "dir", "cat", "type", "head", "tail", "rg", "grep"]);
  if (simpleList.has(bin)) return true;
  if (bin === "find") {
    return !rest.some((t) => ["-delete", "-exec", "-execdir", "-ok", "-okdir"].includes(t));
  }
  if (bin === "git") {
    const sub = rest[0]?.toLowerCase() ?? "";
    if (!["status", "diff", "log", "show", "rev-parse"].includes(sub)) return false;
    return !rest.some((t) => t.startsWith("--output"));
  }
  if (bin === "geese" || bin === "geese.exe") {
    return rest[0]?.toLowerCase() === "validate";
  }
  return false;
}

/** 按设计里的规则 R1–R9 评估一条 bash 命令。 */
export function classifyBashCommand(command: string, worktreeRoot: string): DangerVerdict {
  const trimmed = command.trim();
  const summary = trimmed || "(空命令)";
  if (!trimmed) {
    return { decision: "confirm", rule: "R6", reason: "空命令，无法判定", summary };
  }

  const denyPatterns: Array<[RegExp, string]> = [
    [/\bsudo\b/i, "sudo 提权"],
    [/\brunas\b/i, "runas 提权"],
    [/\bgit\s+push\b/i, "git push"],
    [/\bgit\s+remote\s+(add|set-url)\b/i, "修改 git remote"],
    [/\b(curl|wget)\b/i, "网络下载命令"],
    [/\b(Invoke-WebRequest|iwr)\b/i, "网络下载命令"],
  ];
  for (const [pattern, what] of denyPatterns) {
    if (pattern.test(trimmed)) {
      return { decision: "deny", rule: "R2", reason: `禁止${what}`, summary };
    }
  }
  const outside = findOutsidePath(trimmed, worktreeRoot);
  if (outside) {
    return {
      decision: "deny",
      rule: "R2",
      reason: `命令引用了隔离工作区之外的路径：${outside}`,
      summary,
    };
  }

  const confirmPatterns: Array<[RegExp, string, string]> = [
    [/\brm\b/i, "R3", "删除文件"],
    [/\brmdir\b/i, "R3", "删除目录"],
    [/\bdel\b/i, "R3", "删除文件"],
    [/\berase\b/i, "R3", "删除文件"],
    [/\bRemove-Item\b/i, "R3", "删除文件"],
    [/\brd\s+\/s\b/i, "R3", "删除目录"],
    [/\bmv\b/i, "R3", "移动/覆盖文件"],
    [/\bgit\s+clean\b/i, "R3", "清理未跟踪文件"],
    [/\bgit\s+reset\s+--hard\b/i, "R3", "重置工作区"],
    [/\bgit\s+checkout\s+--\s+\.\s*$/i, "R3", "丢弃工作区改动"],
    [/\bgit\s+restore\s+\./i, "R3", "丢弃工作区改动"],
    [/\bfind\b.*-delete\b/i, "R3", "批量删除文件"],
    [/\bcargo\s+(build|test|run|clean|install|update)\b/i, "R4", "构建/依赖命令"],
    [/\bgeese\s+build\b/i, "R4", "构建命令"],
    [/\bbun\s+(build|install)\b/i, "R4", "构建/依赖命令"],
    [/\b(npm|pnpm|yarn)\s+(install|build)\b/i, "R4", "构建/依赖命令"],
    [/\bpip\s+install\b/i, "R4", "安装依赖"],
    [/\b(taskkill|kill|killall|pkill|Stop-Process)\b/i, "R5", "结束进程"],
  ];
  for (const [pattern, rule, reason] of confirmPatterns) {
    if (pattern.test(trimmed)) {
      return { decision: "confirm", rule, reason, summary };
    }
  }

  if (isWhitelistedReadOnly(trimmed)) {
    return { decision: "allow", rule: "R7", reason: "只读白名单命令", summary };
  }
  return {
    decision: "confirm",
    rule: "R6",
    reason: "白名单之外的命令（可能运行脚本、写文件或耗时）",
    summary,
  };
}

/** 按设计里的规则 R1–R9 评估一次工具调用。 */
export function classifyToolCall(toolName: string, input: unknown, worktreeRoot: string): DangerVerdict {
  const args = (input && typeof input === "object" ? input : {}) as Record<string, unknown>;
  if (toolName === "bash") {
    const command = typeof args.command === "string" ? args.command : "";
    return classifyBashCommand(command, worktreeRoot);
  }
  if (WORKTREE_FILE_TOOLS.has(toolName)) {
    const pathArg = typeof args.path === "string" && args.path.trim() ? args.path : ".";
    const { inside, rel } = isInsideWorktree(worktreeRoot, pathArg);
    const summary = `${toolName} ${pathArg}`;
    if (!inside) {
      return {
        decision: "deny",
        rule: "R1",
        reason: `路径越出隔离工作区：${pathArg}`,
        summary,
      };
    }
    const first = rel.split("/")[0];
    if (first === ".git" || first === ".geese") {
      return {
        decision: "deny",
        rule: "R1",
        reason: `不允许访问隔离工作区内的 ${first}/ 目录：${pathArg}`,
        summary,
      };
    }
    return { decision: "allow", rule: "R9", reason: "工作区内的文件工具", summary };
  }
  if (PASS_TOOL_NAMES.has(toolName)) {
    return { decision: "allow", rule: "R8", reason: "Geese 专属工具", summary: toolName };
  }
  const summary = `${toolName} ${JSON.stringify(args).slice(0, 200)}`;
  return {
    decision: "confirm",
    rule: "R9",
    reason: `未登记的自定义工具：${toolName}`,
    summary,
  };
}

/** `geese validate --json` 下沉后的校验入口；CLI 不可用时返回 null，调用方回退到本地实现。 */
export function runGeeseValidateCli(rootDir: string, target?: string): ValidationReport | null {
  const geeseBin = process.env.GEESE_CLI_BIN ?? "geese";
  const args = ["validate", "--json"];
  if (target && target.trim()) args.push(target.trim());
  try {
    const result = spawnSync(geeseBin, args, { cwd: rootDir, encoding: "utf-8" });
    if (result.error || typeof result.stdout !== "string") return null;
    const text = result.stdout.trim();
    if (!text) return null;
    const parsed = JSON.parse(text) as {
      ok?: boolean;
      checked_files?: unknown;
      issues?: Array<{ file?: unknown; level?: unknown; message?: unknown }>;
    };
    if (!parsed || typeof parsed !== "object" || !Array.isArray(parsed.issues)) return null;
    const issues: ValidationIssue[] = parsed.issues.map((issue) => ({
      file: String(issue.file ?? ""),
      level: issue.level === "warning" ? "warning" : "error",
      message: String(issue.message ?? ""),
    }));
    const checkedFiles = Array.isArray(parsed.checked_files)
      ? parsed.checked_files.map((item) => String(item))
      : [];
    return {
      ok:
        typeof parsed.ok === "boolean"
          ? parsed.ok
          : issues.every((issue) => issue.level !== "error"),
      checkedFiles,
      issues,
    };
  } catch {
    return null;
  }
}

export interface ReloadOptions {
  geeseBin?: string;
  timeoutMs?: number;
  pollIntervalMs?: number;
  spawnReload?: (geeseBin: string, rootDir: string) => void;
}

export async function triggerGeeseReload(
  rootDir: string,
  options: ReloadOptions = {}
): Promise<ReloadResult> {
  const geeseBin = options.geeseBin ?? process.env.GEESE_CLI_BIN ?? "geese";
  const timeoutMs = options.timeoutMs ?? 5000;
  const pollIntervalMs = options.pollIntervalMs ?? 100;

  const before = readDevState(rootDir);
  const previousPid = before?.pid ?? null;
  const previousStartedAt = before?.started_at ?? null;

  try {
    if (options.spawnReload) {
      options.spawnReload(geeseBin, rootDir);
    } else {
      const child = spawn(geeseBin, ["reload"], {
        cwd: rootDir,
        detached: true,
        stdio: "ignore",
      });
      child.on("error", () => {});
      child.unref();
    }
  } catch (err: any) {
    return {
      ok: false,
      previousPid,
      newPid: null,
      kind: null,
      message: `启动 \`${geeseBin} reload\` 失败：${err?.message ?? String(err)}`,
    };
  }

  const deadline = Date.now() + timeoutMs;
  while (Date.now() <= deadline) {
    const current = readDevState(rootDir);
    if (
      current &&
      (current.pid !== previousPid || current.started_at !== previousStartedAt) &&
      current.pid > 0
    ) {
      return {
        ok: true,
        previousPid,
        newPid: current.pid,
        kind: current.kind,
        message: previousPid
          ? `已重启调试预览窗口（旧 PID ${previousPid} → 新 PID ${current.pid}，模式 ${current.kind}）`
          : `已拉起调试预览窗口（PID ${current.pid}，模式 ${current.kind}）`,
      };
    }
    await new Promise((r) => setTimeout(r, pollIntervalMs));
  }

  return {
    ok: false,
    previousPid,
    newPid: null,
    kind: null,
    message: `已在后台触发 \`${geeseBin} reload\`，但在 ${timeoutMs}ms 内未检测到 .geese/dev.json 更新（请确认已先构建 geese_game：cd crates/game_runtime && cargo build）`,
  };
}

/**
 * Geese 引擎内置 Pi Extension 工厂。
 */
export const geeseExtension: ExtensionFactory = (pi: ExtensionAPI) => {
  pi.on("before_agent_start", async (event) => {
    return {
      systemPrompt: `${event.systemPrompt}\n\n${GEESE_ENGINE_PROMPT}`,
    };
  });

  // 危险操作闸门（规则清单 R1–R9）：放行 / 面板确认 / 直接拒绝。
  pi.on("tool_call", async (event, ctx) => {
    const verdict = classifyToolCall(event.toolName, event.input, ctx.cwd);
    if (verdict.decision === "allow") return undefined;
    if (verdict.decision === "deny") {
      return { block: true, reason: `已拒绝（${verdict.rule}）：${verdict.reason}` };
    }
    if (!ctx.hasUI) {
      return {
        block: true,
        reason: `无法确认（没有交互界面，${verdict.rule}）：${verdict.reason}`,
      };
    }
    const ok = await ctx.ui.confirm(
      `需要确认（${verdict.rule}）：${verdict.reason}`,
      verdict.summary || event.toolName
    );
    if (!ok) {
      return { block: true, reason: `用户拒绝（${verdict.rule}）：${verdict.reason}` };
    }
    return undefined;
  });

  pi.registerTool({
    name: "geese_project_info",
    label: "Geese Project Info",
    description:
      "读取当前 Geese 工程的 config/project.toml 配置、场景/材质/模型/脚本资产列表，以及 .geese/dev.json 调试预览窗口运行状态。",
    parameters: Type.Object({}),
    async execute(_toolCallId, _params, _signal, _onUpdate, ctx) {
      const info = collectProjectInfo(ctx.cwd);
      const devLine = info.devWindow
        ? `PID ${info.devWindow.pid} (${info.devWindow.kind}, ${info.devWindow.alive ? "运行中" : "已退出"})`
        : "未运行";
      const summary = [
        `工程名称: ${info.projectName}`,
        `工程根目录: ${info.root}`,
        `运行类型: ${info.gameType}`,
        `默认场景: ${info.configuredScene}`,
        `调试窗口: ${devLine}`,
        `场景文件 (${info.scenes.length}): ${info.scenes.join(", ") || "无"}`,
        `材质文件 (${info.materials.length}): ${info.materials.join(", ") || "无"}`,
        `模型文件 (${info.models.length}): ${info.models.join(", ") || "无"}`,
        `脚本文件 (${info.scripts.length}): ${info.scripts.join(", ") || "无"}`,
      ].join("\n");
      return {
        content: [{ type: "text", text: summary }],
        details: info,
      };
    },
  });

  pi.registerTool({
    name: "geese_validate_scene",
    label: "Validate Geese Assets",
    description:
      "校验当前工程下的 .scene.json 场景文件与 .material.json 材质文件（JSON 语法、核心字段、引用的 glTF/GLB 模型路径及 Python behavior 脚本类定义）。",
    parameters: Type.Object({
      path: Type.Optional(
        Type.String({
          description:
            "可选：只校验指定的相对路径（如 assets/scenes/default.scene.json）；省略则校验工程内全部场景与材质文件。",
        })
      ),
    }),
    async execute(_toolCallId, params, _signal, _onUpdate, ctx) {
      const report =
        runGeeseValidateCli(ctx.cwd, params.path) ?? validateProjectAssets(ctx.cwd, params.path);
      const lines: string[] = [
        `校验结果: ${report.ok ? "通过" : "存在错误"}（共检查 ${report.checkedFiles.length} 个文件）`,
      ];
      for (const issue of report.issues) {
        lines.push(`- [${issue.level.toUpperCase()}] ${issue.file}: ${issue.message}`);
      }
      return {
        content: [{ type: "text", text: lines.join("\n") }],
        details: report,
      };
    },
  });

  pi.registerTool({
    name: "geese_reload",
    label: "Reload Geese Preview",
    description:
      "在后台调用 `geese reload` 重启当前工程的调试预览窗口，并等待 .geese/dev.json 更新为新进程 PID 后立即返回（不阻塞当前会话）。",
    parameters: Type.Object({}),
    async execute(_toolCallId, _params, _signal, _onUpdate, ctx) {
      const result = await triggerGeeseReload(ctx.cwd);
      return {
        content: [{ type: "text", text: result.message }],
        details: result,
      };
    },
  });
};
