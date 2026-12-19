// No device, memory, shell or chat tools. A fresh Pi agent may propose one
// action for the frozen observation. Rust owns the image and the final checks.
import { Agent } from "@earendil-works/pi-agent-core";
import { AssistantMessageEventStream } from "@earendil-works/pi-ai";
import { compile, int, lit, obj, oneOf, str, union } from "@earendil-works/pi-schema";

const proposal = "propose_game_action";
const closed = fields => obj(fields, { additionalProperties: false });
const range = (minimum, maximum) => int({ minimum, maximum });
const line = (maxLength, minLength = 1) => str({
  minLength, maxLength, pattern: "^[^\\u0000-\\u001f\\u007f-\\u009f\\u200b-\\u200f\\u2028-\\u202e\\u2066-\\u2069\\ufeff]*$",
});
const scene = { x: range(120, 820), y: range(180, 760) };
const steps = {
  move: { key: oneOf(["W", "A", "S", "D", "Q", "E"]), ms: range(100, 800) },
  approach: { x: range(390, 610), y: range(300, 530) },
  target: {}, attack: {}, cast: { slot: range(1, 10) }, interact: {},
  npc: scene, flight_service: {}, flight_ready: {},
  flight: { destination: line(48), x: range(25, 900), y: range(65, 915) },
  airborne: {}, jump: {}, map: {}, journal: {},
  dialog: { title: line(64), button: oneOf(["quest", "continue", "accept", "complete"]) },
  point: scene, wait: {}, done: { reason: line(100) }, stop: { reason: line(100) },
};

function proposalSchema(question) {
  const { goal, state, history } = JSON.parse(question);
  if (typeof goal !== "string" || !goal.trim() || typeof state !== "string" || !state.trim()
      || !Array.isArray(history) || history.length > 8 || history.some(s => typeof s !== "string")) {
    throw Error("invalid observation");
  }
  // Legacy callers supply plain observation text. Only a top-level field in
  // the host state can narrow the schema, never the goal or a history entry.
  const observed = state.trimStart().startsWith("{") ? JSON.parse(state) : {};
  const names = Object.hasOwn(observed, "allowed_actions") ? observed.allowed_actions : Object.keys(steps);
  if (!Array.isArray(names) || !names.length || new Set(names).size !== names.length
      || names.some(name => typeof name !== "string" || !Object.hasOwn(steps, name))) {
    throw Error("invalid action scope");
  }
  const variants = names.map(name => closed({ action: lit(name), ...steps[name] }));
  return closed({ progress: line(200, 0), step: variants.length === 1 ? variants[0] : union(variants) });
}

export async function runPilot(request, invoke, signal, usage) {
  const { model: id, question, policy } = request;
  if (request.frames !== 1 || request.voice || request.toolsEnabled || signal?.aborted
      || typeof id !== "string" || !id.trim() || typeof policy !== "string" || !policy.trim()) {
    throw Error("invalid pilot turn");
  }
  const parameters = proposalSchema(question);
  const strict = compile(parameters);
  const model = { id, name: id, provider: "xideng", api: "xideng", baseUrl: "", reasoning: false,
    input: ["text", "image"], cost: usage.cost, contextWindow: 0, maxTokens: 0 };
  let requested = false;
  let raw;
  const tool = {
    name: proposal, label: proposal, parameters,
    description: "仅为当前帧提议一个授权动作，由本机另行核验，不执行游戏输入。",
    async execute(_, args) {
      // Keep the unmodified wire text for Rust's duplicate-key and integer
      // checks. Neither coercion nor reserialization may repair a bad reply.
      if (signal?.aborted || !strict.check(args)) throw Error("invalid proposal");
      return { content: [{ type: "text", text: raw }], details: {}, terminate: true };
    },
  };
  const agent = new Agent({
    initialState: { model, systemPrompt: policy, tools: [tool] },
    toolExecution: "sequential",
    finishTurn: async () => ({ action: "end" }),
    streamFn: async (_, { messages }) => {
      if (requested || signal?.aborted) throw Error("pilot budget");
      requested = true;
      const user = messages.find(m => m.role === "user");
      const text = typeof user?.content === "string" ? user.content : user?.content?.[0]?.text;
      const reply = await invoke("pilot_completion", {
        policy: messages.find(m => m.role === "system")?.content,
        question: text, tool: proposal,
      });
      // The model wire format is the tool argument object, including on
      // gateways that reject HTTP tools. Never probe or replay an observation.
      if (signal?.aborted || typeof reply?.text !== "string" || Object.keys(reply).length !== 1
          || [...reply.text].length >= 1500) throw Error("invalid pilot response");
      raw = reply.text;
      const args = JSON.parse(raw);
      if (!strict.check(args)) throw Error("invalid pilot action");
      const message = {
        role: "assistant", api: model.api, provider: model.provider, model: id,
        usage, timestamp: Date.now(), stopReason: "toolUse",
        content: [{ type: "toolCall", id: "proposal", name: proposal, arguments: args }],
      };
      const stream = new AssistantMessageEventStream();
      stream.push({ type: "done", reason: "toolUse", message });
      stream.end();
      return stream;
    },
  });
  const interrupt = () => agent.abort();
  signal?.addEventListener("abort", interrupt, { once: true });
  try {
    await agent.prompt(question);
    const result = agent.state.messages.at(-1);
    if (signal?.aborted || result?.role !== "toolResult" || result.toolName !== proposal
        || result.isError || result.content[0]?.text !== raw) throw Error("pilot rejected");
    return result.content[0].text;
  } finally {
    signal?.removeEventListener("abort", interrupt);
  }
}
