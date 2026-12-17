import { describe, it, expect, afterEach } from "bun:test";
import { ai, AiResponse } from "../src/index.js";
import { setupServer, type SetupServerApi } from "../src/node.js";

let activeServer: SetupServerApi | null = null;

afterEach(() => {
  activeServer?.close();
  activeServer = null;
});

async function readStreamChunks(res: Response): Promise<string[]> {
  expect(res.body).not.toBeNull();
  const reader = res.body!.getReader();
  const decoder = new TextDecoder();
  const chunks: string[] = [];
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(decoder.decode(value, { stream: true }));
  }
  return chunks;
}

describe("First-class AI DSL (ai.* & AiResponse)", () => {
  it("handles OpenAI Chat, OpenAI Responses, Anthropic Messages, and Gemini in BOTH buffered JSON and live ReadableStream SSE modes", async () => {
    const server = setupServer(
      ai.openai.chat(
        ({ prompt, hasToolResult, toolResults }) => {
          if (hasToolResult) {
            return AiResponse.text(
              `Done: ${toolResults[0]?.name} => ${toolResults[0]?.content}`
            );
          }
          if (prompt?.includes("deploy")) {
            return AiResponse.toolCall("deploy_service", { target: "prod" });
          }
          return AiResponse.text(`Chat echo: ${prompt}`);
        },
        { id: "ai-openai-chat" }
      ),
      ai.openai.responses(({ prompt }) =>
        AiResponse.text(`Responses echo: ${prompt}`)
      ),
      ai.anthropic.messages(({ prompt }) =>
        AiResponse.thinking("analyzing logs", `Claude answer: ${prompt}`)
      ),
      ai.gemini.generate(({ model, prompt }) =>
        AiResponse.text(`Gemini(${model}): ${prompt}`)
      )
    );
    activeServer = server;
    server.listen({ onUnhandledRequest: "error" });

    // 1. OpenAI Chat — buffered JSON (stream: false) + multi-turn tool call
    const chatTurn1 = await fetch("https://api.openai.com/v1/chat/completions", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "gpt-4.1",
        stream: false,
        messages: [{ role: "user", content: "Please deploy api" }],
      }),
    });
    expect(chatTurn1.status).toBe(200);
    const turn1Json = (await chatTurn1.json()) as any;
    expect(turn1Json.model).toBe("gpt-4.1");
    expect(turn1Json.choices[0].finish_reason).toBe("tool_calls");
    expect(turn1Json.choices[0].message.tool_calls[0].function.name).toBe(
      "deploy_service"
    );
    const callId = turn1Json.choices[0].message.tool_calls[0].id;

    // 2. OpenAI Chat — live ReadableStream SSE (stream: true) with tool result!
    const chatTurn2 = await fetch("https://api.openai.com/v1/chat/completions", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "gpt-4.1",
        stream: true,
        messages: [
          { role: "user", content: "Please deploy api" },
          {
            role: "assistant",
            content: null,
            tool_calls: [
              {
                id: callId,
                type: "function",
                function: {
                  name: "deploy_service",
                  arguments: '{"target":"prod"}',
                },
              },
            ],
          },
          { role: "tool", tool_call_id: callId, content: "ok-v42" },
        ],
      }),
    });
    expect(chatTurn2.status).toBe(200);
    expect(chatTurn2.headers.get("content-type")).toContain("text/event-stream");
    const chatChunks = await readStreamChunks(chatTurn2);
    expect(chatChunks.length).toBeGreaterThan(2);
    const chatWire = chatChunks.join("");
    expect(chatWire).toContain("deploy_service");
    expect(chatWire).toContain("ok-v42");
    expect(chatWire).toContain("data: [DONE]");

    // 3. OpenAI Responses — buffered JSON & streaming SSE
    const respJsonRes = await fetch("https://api.openai.com/v1/responses", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "gpt-4.1",
        stream: false,
        input: "hello responses",
      }),
    });
    const respJson = (await respJsonRes.json()) as any;
    expect(respJson.output_text).toBe("Responses echo: hello responses");

    const respSseRes = await fetch("https://api.openai.com/v1/responses", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "gpt-4.1",
        stream: true,
        input: "stream responses",
      }),
    });
    expect(respSseRes.headers.get("content-type")).toContain("text/event-stream");
    const respSseWire = (await readStreamChunks(respSseRes)).join("");
    expect(respSseWire).toContain("event: response.output_text.delta");
    expect(respSseWire).toContain("event: response.completed");

    // 4. Anthropic Messages — buffered JSON & streaming SSE with thinking
    const anthJsonRes = await fetch("https://api.anthropic.com/v1/messages", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "claude-sonnet-4-5-20250929",
        stream: false,
        messages: [{ role: "user", content: "check cluster" }],
      }),
    });
    const anthJson = (await anthJsonRes.json()) as any;
    expect(anthJson.content.some((b: any) => b.type === "thinking")).toBe(true);
    expect(
      anthJson.content.find((b: any) => b.type === "text")?.text
    ).toBe("Claude answer: check cluster");

    const anthSseRes = await fetch("https://api.anthropic.com/v1/messages", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "claude-sonnet-4-5-20250929",
        stream: true,
        messages: [{ role: "user", content: "stream cluster" }],
      }),
    });
    expect(anthSseRes.headers.get("content-type")).toContain("text/event-stream");
    const anthSseWire = (await readStreamChunks(anthSseRes)).join("");
    expect(anthSseWire).toContain("thinking_delta");
    expect(anthSseWire).toContain("text_delta");
    expect(anthSseWire).toContain("event: message_stop");

    // 5. Gemini — buffered JSON & streaming SSE
    const gemJsonRes = await fetch(
      "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
      {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          contents: [{ role: "user", parts: [{ text: "hi gemini" }] }],
        }),
      }
    );
    const gemJson = (await gemJsonRes.json()) as any;
    expect(gemJson.candidates[0].content.parts[0].text).toBe(
      "Gemini(gemini-2.5-pro): hi gemini"
    );

    const gemSseRes = await fetch(
      "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
      {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          contents: [{ role: "user", parts: [{ text: "stream gemini" }] }],
        }),
      }
    );
    expect(gemSseRes.headers.get("content-type")).toContain("text/event-stream");
    const gemSseWire = (await readStreamChunks(gemSseRes)).join("");
    expect(gemSseWire).toContain("gemini-2.5-flash");
    expect(gemSseWire).toContain("STOP");

    expect(server.verify("ai-openai-chat", 2)).toBe(2);
  });

  it("supports matcher filters, AiResponse.error (429 rate limit), and fall-through", async () => {
    const server = setupServer(
      ai.openai.chat(
        { prompt: "rate-limit-me" },
        () =>
          AiResponse.error({
            kind: "rate_limit",
            message: "Slow down",
            retryAfter: 5,
          }),
        { once: true }
      ),
      ai.openai.chat(({ prompt }) => AiResponse.text(`Fallback: ${prompt}`))
    );
    activeServer = server;
    server.listen({ onUnhandledRequest: "error" });

    // 1st call hits rate-limit error mock (once: true)
    const r1 = await fetch("https://api.openai.com/v1/chat/completions", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "gpt-4o",
        messages: [{ role: "user", content: "please rate-limit-me" }],
      }),
    });
    expect(r1.status).toBe(429);
    expect(r1.headers.get("retry-after")).toBe("5");
    const errBody = (await r1.json()) as any;
    expect(errBody.error.message).toContain("Slow down");

    // 2nd call falls through to default handler
    const r2 = await fetch("https://api.openai.com/v1/chat/completions", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "gpt-4o",
        messages: [{ role: "user", content: "please rate-limit-me" }],
      }),
    });
    expect(r2.status).toBe(200);
    const okBody = (await r2.json()) as any;
    expect(okBody.choices[0].message.content).toBe(
      "Fallback: please rate-limit-me"
    );
  });
});
