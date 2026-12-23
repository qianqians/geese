import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  classifyBashCommand,
  classifyToolCall,
  collectProjectInfo,
  geeseExtension,
  parseProjectToml,
  triggerGeeseReload,
  validateProjectAssets,
} from "../src/geese-extension.js";

const tempDirs: string[] = [];

function makeTempProject(): string {
  const dir = mkdtempSync(join(tmpdir(), "geese-agent-test-"));
  tempDirs.push(dir);
  mkdirSync(join(dir, "config"), { recursive: true });
  mkdirSync(join(dir, "assets", "scenes"), { recursive: true });
  mkdirSync(join(dir, "assets", "materials"), { recursive: true });
  mkdirSync(join(dir, "assets", "models"), { recursive: true });
  mkdirSync(join(dir, "scripts"), { recursive: true });

  writeFileSync(
    join(dir, "config", "project.toml"),
    `[project]\nname = "demo_proj"\ntemplate = "empty"\nscene = "assets/scenes/default.scene.json"\n`,
    "utf-8"
  );

  writeFileSync(
    join(dir, "scripts", "spin.py"),
    `class Spin(behavior):\n    def update(self, dt):\n        pass\n`,
    "utf-8"
  );

  writeFileSync(join(dir, "assets", "models", "box.glb"), "dummy-glb", "utf-8");

  writeFileSync(
    join(dir, "assets", "scenes", "default.scene.json"),
    JSON.stringify(
      {
        version: "1.0",
        name: "default",
        models: [
          {
            id: "box_1",
            path: "assets/models/box.glb",
            transform: { translation: [0, 0, 0], rotation: [0, 0, 0], scale: [1, 1, 1] },
            script: [{ path: "scripts/spin.py", class: "Spin", props: { speed: 90 } }],
          },
        ],
        objects: [
          {
            object_type: "plane",
            position: [0, -1, 0],
            scale: [10, 1, 10],
            color: [0.35, 0.35, 0.38],
          },
        ],
        environment: {
          ambient: [0.1, 0.1, 0.1],
          directional_lights: [{ direction: [0, -1, 0], color: [1, 1, 1], intensity: 1.0 }],
        },
      },
      null,
      2
    ),
    "utf-8"
  );

  writeFileSync(
    join(dir, "assets", "materials", "gold.material.json"),
    JSON.stringify(
      {
        version: 1,
        name: "gold",
        base_color: [1.0, 0.84, 0.0, 1.0],
        metallic: 0.9,
        roughness: 0.2,
        emissive: [0.0, 0.0, 0.0],
        alpha: { mode: "Opaque", cutoff: 0.5 },
      },
      null,
      2
    ),
    "utf-8"
  );

  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      // ignore cleanup errors
    }
  }
});

describe("Geese Agent Extension", () => {
  test("parseProjectToml extracts project name, scene and game type", () => {
    const parsed = parseProjectToml(
      `# comment\n[project]\nname = "jump"\nscene = "assets/scenes/main.scene.json"\n\n[game]\ntype = "python"\n`
    );
    expect(parsed.name).toBe("jump");
    expect(parsed.scene).toBe("assets/scenes/main.scene.json");
    expect(parsed.gameType).toBe("python");
  });

  test("collectProjectInfo enumerates project assets and dev window state", () => {
    const root = makeTempProject();
    mkdirSync(join(root, ".geese"), { recursive: true });
    writeFileSync(
      join(root, ".geese", "dev.json"),
      JSON.stringify({
        pid: process.pid,
        cwd: root,
        argv: ["geese_game", root, "assets/scenes/default.scene.json"],
        kind: "scene",
        started_at: 1763000000,
      }),
      "utf-8"
    );

    const info = collectProjectInfo(root);
    expect(info.projectName).toBe("demo_proj");
    expect(info.configuredScene).toBe("assets/scenes/default.scene.json");
    expect(info.scenes).toEqual(["assets/scenes/default.scene.json"]);
    expect(info.materials).toEqual(["assets/materials/gold.material.json"]);
    expect(info.models).toEqual(["assets/models/box.glb"]);
    expect(info.scripts).toEqual(["scripts/spin.py"]);
    expect(info.devWindow?.pid).toBe(process.pid);
    expect(info.devWindow?.alive).toBe(true);
  });

  test("validateProjectAssets passes on valid project and catches broken references", () => {
    const root = makeTempProject();
    const okReport = validateProjectAssets(root);
    expect(okReport.ok).toBe(true);
    expect(okReport.issues).toHaveLength(0);

    // Write a scene with invalid object_type, missing model, and missing script class
    writeFileSync(
      join(root, "assets", "scenes", "broken.scene.json"),
      JSON.stringify({
        version: "1.0",
        name: "broken",
        models: [{ id: "m1", path: "assets/models/missing.glb" }],
        objects: [
          {
            object_type: "pyramid",
            position: [0, 0],
            script: [{ path: "scripts/spin.py", class: "NonExistentClass" }],
          },
        ],
      }),
      "utf-8"
    );

    const badReport = validateProjectAssets(root, "assets/scenes/broken.scene.json");
    expect(badReport.ok).toBe(false);
    const messages = badReport.issues.map((i) => i.message).join("\n");
    expect(messages).toContain("missing.glb");
    expect(messages).toContain("object_type 无效");
    expect(messages).toContain("position 必须是长度为 3");
    expect(messages).toContain("NonExistentClass");
  });

  test("triggerGeeseReload detects updated .geese/dev.json PID", async () => {
    const root = makeTempProject();
    mkdirSync(join(root, ".geese"), { recursive: true });
    writeFileSync(
      join(root, ".geese", "dev.json"),
      JSON.stringify({
        pid: 1001,
        cwd: root,
        argv: ["geese_game"],
        kind: "scene",
        started_at: 100,
      }),
      "utf-8"
    );

    const result = await triggerGeeseReload(root, {
      timeoutMs: 1000,
      pollIntervalMs: 30,
      spawnReload: (_bin, dir) => {
        setTimeout(() => {
          writeFileSync(
            join(dir, ".geese", "dev.json"),
            JSON.stringify({
              pid: 2002,
              cwd: dir,
              argv: ["geese_game"],
              kind: "scene",
              started_at: 200,
            }),
            "utf-8"
          );
        }, 50);
      },
    });

    expect(result.ok).toBe(true);
    expect(result.previousPid).toBe(1001);
    expect(result.newPid).toBe(2002);
  });

  test("geeseExtension registers before_agent_start hook and 3 Geese tools", async () => {
    const handlers = new Map<string, Function>();
    const tools = new Map<string, any>();

    const mockPi: any = {
      on(event: string, handler: Function) {
        handlers.set(event, handler);
      },
      registerTool(tool: any) {
        tools.set(tool.name, tool);
      },
    };

    await geeseExtension(mockPi);
    expect(handlers.has("before_agent_start")).toBe(true);
    expect([...tools.keys()].sort()).toEqual([
      "geese_project_info",
      "geese_reload",
      "geese_validate_scene",
    ]);

    const promptResult = await handlers.get("before_agent_start")!({
      systemPrompt: "BASE_PROMPT",
    });
    expect(promptResult.systemPrompt).toContain("BASE_PROMPT");
    expect(promptResult.systemPrompt).toContain("<geese-engine-context>");

    const root = makeTempProject();
    const infoResult = await tools
      .get("geese_project_info")
      .execute("c1", {}, undefined, undefined, { cwd: root });
    expect(infoResult.content[0].text).toContain("demo_proj");

    const validateResult = await tools
      .get("geese_validate_scene")
      .execute("c2", {}, undefined, undefined, { cwd: root });
    expect(validateResult.content[0].text).toContain("校验结果: 通过");
  });

  test("危险操作规则 R1/R2：路径越界与越权外联直接拒绝", () => {
    const root = makeTempProject();
    const verdict = (tool: string, input: unknown) => classifyToolCall(tool, input, root);

    // R1：worktree 内的文件工具放行；越出 worktree 或落在 .git/.geese 拒绝
    expect(verdict("write", { path: "assets/scenes/default.scene.json" }).decision).toBe("allow");
    expect(verdict("write", { path: "../outside.txt" })).toMatchObject({
      decision: "deny",
      rule: "R1",
    });
    expect(verdict("read", { path: "C:\\Windows\\win.ini" }).decision).toBe("deny");
    expect(verdict("edit", { path: ".git/config" })).toMatchObject({ decision: "deny", rule: "R1" });
    expect(verdict("write", { path: ".geese/daemon.json" })).toMatchObject({
      decision: "deny",
      rule: "R1",
    });

    // R2：提权、push、改 remote、网络命令、worktree 外路径
    expect(classifyBashCommand("sudo rm -rf /", root)).toMatchObject({ decision: "deny", rule: "R2" });
    expect(classifyBashCommand("git push origin main", root).decision).toBe("deny");
    expect(classifyBashCommand("git remote add x https://e", root).decision).toBe("deny");
    expect(classifyBashCommand("curl http://example.com", root).decision).toBe("deny");
    expect(classifyBashCommand("cat ../outside.txt", root)).toMatchObject({
      decision: "deny",
      rule: "R2",
    });
  });

  test("危险操作规则 R3–R5：删除/构建/进程控制需要确认", () => {
    const root = makeTempProject();
    const confirmCases: Array<[string, string]> = [
      ["rm assets/models/box.glb", "R3"],
      ["Remove-Item scripts/spin.py", "R3"],
      ["git reset --hard", "R3"],
      ["cargo build", "R4"],
      ["geese build editors", "R4"],
      ["npm install", "R4"],
      ["taskkill /F /PID 1234", "R5"],
    ];
    for (const [command, rule] of confirmCases) {
      expect(classifyBashCommand(command, root), command).toMatchObject({
        decision: "confirm",
        rule,
      });
    }
  });

  test("危险操作规则 R6–R9：只读白名单放行、其余命令确认、专属工具放行", () => {
    const root = makeTempProject();
    for (const command of [
      "ls",
      "git status",
      "git diff --stat",
      "geese validate --json",
      "find . -name '*.scene.json'",
    ]) {
      expect(classifyBashCommand(command, root), command).toMatchObject({
        decision: "allow",
        rule: "R7",
      });
    }
    // 管道/重定向/脚本执行/找不到白名单的默认确认
    expect(classifyBashCommand("python -c \"print(1)\"", root)).toMatchObject({
      decision: "confirm",
      rule: "R6",
    });
    expect(classifyBashCommand("ls | head", root)).toMatchObject({
      decision: "confirm",
      rule: "R6",
    });
    expect(classifyBashCommand("echo hi > out.txt", root)).toMatchObject({
      decision: "confirm",
      rule: "R6",
    });
    // find -delete 命中删除规则而不是只读白名单
    expect(classifyBashCommand("find . -delete", root)).toMatchObject({
      decision: "confirm",
      rule: "R3",
    });

    expect(classifyToolCall("geese_project_info", {}, root)).toMatchObject({
      decision: "allow",
      rule: "R8",
    });
    expect(classifyToolCall("geese_validate_scene", {}, root).decision).toBe("allow");
    expect(classifyToolCall("some_custom_tool", { x: 1 }, root)).toMatchObject({
      decision: "confirm",
      rule: "R9",
    });
  });

  test("tool_call 钩子：需确认时暂停询问，拒绝则 block，允许则放行", async () => {
    const handlers = new Map<string, Function>();
    const mockPi: any = {
      on(event: string, handler: Function) {
        handlers.set(event, handler);
      },
      registerTool() {},
    };
    await geeseExtension(mockPi);
    const hook = handlers.get("tool_call")!;
    const root = makeTempProject();
    let asked = 0;
    let answer = false;
    const ctx = {
      cwd: root,
      hasUI: true,
      ui: {
        async confirm() {
          asked += 1;
          return answer;
        },
      },
    };

    const denied = await hook(
      { toolName: "bash", input: { command: "rm assets/models/box.glb" } },
      ctx
    );
    expect(asked).toBe(1);
    expect(denied?.block).toBe(true);

    answer = true;
    const allowed = await hook(
      { toolName: "bash", input: { command: "rm assets/models/box.glb" } },
      ctx
    );
    expect(asked).toBe(2);
    expect(allowed).toBeUndefined();

    // 放行项不询问面板
    const readVerdict = await hook(
      { toolName: "read", input: { path: "assets/scenes/default.scene.json" } },
      ctx
    );
    expect(asked).toBe(2);
    expect(readVerdict).toBeUndefined();
  });
});
