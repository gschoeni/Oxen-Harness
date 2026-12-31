// Opt-in compatibility check. RPC.md pins the package version and install command.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const binary = resolve(process.argv[2] ?? "target/debug/oxen-harness");
const modules = resolve(process.argv[3] ?? "node_modules");
const { GenericACPAgentClient } = await import(pathToFileURL(join(
  modules, "@getpaseo/server/dist/server/server/agent/providers/generic-acp-agent.js",
)));
const { default: pino } = await import(pathToFileURL(join(modules, "pino/pino.js")));
const { agents } = JSON.parse(execFileSync(binary, ["acp", "--paseo-config"]));
const provider = agents.providers.oxen;
assert.equal(provider.extends, "acp");

const cwd = mkdtempSync(join(tmpdir(), "oxen-paseo-"));
let calls = 0;
const server = http.createServer(async (req, res) => {
  for await (const _chunk of req) { /* drain the body */ }
  assert.equal(req.url, "/chat/completions");
  const delta = calls++ === 0 ? {
    tool_calls: [{
      index: 0, id: "test-edit", type: "function",
      function: {
        name: "write_file",
        arguments: JSON.stringify({ path: "example.txt", content: "test" }),
      },
    }],
  } : { content: "Hello from Oxen" };
  const finish_reason = delta.tool_calls ? "tool_calls" : "stop";
  const data = JSON.stringify({ choices: [{ index: 0, delta, finish_reason }] });
  res.writeHead(200, { "Content-Type": "text/event-stream" });
  res.end("data: " + data + "\n\ndata: [DONE]\n\n");
});

let session;
try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const client = new GenericACPAgentClient({
    logger: pino({ level: "warn" }),
    command: provider.command,
    env: {
      HOME: cwd, OXEN_HARNESS_DIR: join(cwd, "config"), OXEN_API_KEY: "test",
      OXEN_BASE_URL: "http://127.0.0.1:" + server.address().port,
    },
  });
  const catalog = await client.fetchCatalog({ scope: "workspace", cwd, force: false });
  assert.ok(catalog.models.length);
  session = await client.createSession({ provider: "acp", cwd });
  let approved = false;
  session.subscribe((event) => {
    if (event.type === "permission_requested") {
      assert.equal(approved, false);
      approved = true;
      void session.respondToPermission(event.request.id, { behavior: "allow" });
    }
  });
  const result = await session.run("Write a test file");
  assert.ok(approved);
  assert.equal(result.finalText, "Hello from Oxen");
  assert.equal(readFileSync(join(cwd, "example.txt"), "utf8"), "test");
  const handle = session.describePersistence();
  await session.close();
  session = await client.resumeSession(handle);
  const history = [];
  for await (const event of session.streamHistory()) history.push(event.item.type);
  for (const kind of ["user_message", "tool_call", "assistant_message"]) {
    assert.ok(history.includes(kind), kind);
  }
  const next = await session.run("Continue");
  assert.equal(next.finalText, "Hello from Oxen");
  assert.equal(calls, 3);
  console.log("Paseo passed discovery, approval, editing, reply, restart, history and continuation");
} finally {
  await session?.close();
  server.close();
  rmSync(cwd, { recursive: true, force: true });
}
