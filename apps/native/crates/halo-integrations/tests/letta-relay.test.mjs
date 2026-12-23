import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const relay = fileURLToPath(new URL("../../../../../hooks/agent-halo-hook.mjs", import.meta.url));

test("Letta relay forwards presence without request text", { timeout: 10_000 }, async (t) => {
  const home = await mkdtemp(join(tmpdir(), "halo-integrations-relay-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const requests = [];
  const server = createServer(async (request, response) => {
    request.setEncoding("utf8");
    let body = "";
    for await (const chunk of request) body += chunk;
    requests.push({ path: request.url, body });
    response.writeHead(202).end();
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const modDir = join(home, ".letta", "mods");
  await mkdir(modDir, { recursive: true });
  await writeFile(join(modDir, "agent-halo.config.json"), JSON.stringify({
    host: "127.0.0.1",
    port: server.address().port,
  }));

  const marker = "synthetic question to keep inside Letta";
  for (const [event, path] of [
    ["Notification", "/hook/attention"],
    ["PermissionRequest", "/hook/attention"],
    ["Stop", "/hook/stop"],
  ]) {
    const child = spawn(process.execPath, [relay], {
      env: { HOME: home },
      stdio: ["pipe", "ignore", "inherit"],
    });
    const closed = once(child, "close");
    child.stdin.end(JSON.stringify({
      event_type: event,
      working_directory: "/synthetic/project",
      agent_id: "agent-fixture",
      conversation_id: "conversation-fixture",
      message: marker,
      tool_name: marker,
      permission: { type: "exec_command", question: marker },
      questions: [marker],
    }));
    assert.deepEqual(await closed, [0, null]);
    const request = requests.shift();
    assert.equal(request.path, path);
    assert.ok(!request.body.includes(marker));
    const { hookId, ...payload } = JSON.parse(request.body);
    assert.match(hookId, /^[\da-f-]{36}$/);
    assert.deepEqual(payload, {
      hookEventName: event,
      source: "hook",
      workingDirectory: "/synthetic/project",
      agentId: "agent-fixture",
      conversationId: "conversation-fixture",
      toolName: "exec_command",
    });
  }
  assert.deepEqual(requests, []);
});
