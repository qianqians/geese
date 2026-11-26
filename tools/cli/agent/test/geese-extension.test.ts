import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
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
});
