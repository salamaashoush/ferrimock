/**
 * First-class MCP (Model Context Protocol) handler DSL & `McpResponse` builders.
 *
 * Peer of `http.*` and `graphql.*` — works identically in `setupServer(...)`,
 * `FerrimockInterceptor`, `@ferrimock/playwright`, and QuickJS scripts.
 */

import {
  mcp as nativeMcp,
  type HandlerResponse,
  type McpHandlerOptions as NativeMcpHandlerOptions,
  type McpRequestInfo,
  type RequestHandler,
} from "@ferrimock/node";
import { isPassthrough, PASSTHROUGH_HEADER } from "./msw-compat.js";
import { normalizeResult, registerCollected } from "./registration.js";

const MCP_RESPONSE_TAG = Symbol.for("ferrimock.mcpResponse");
const MCP_STREAM_TAG = Symbol.for("ferrimock.mcpStreamResponse");

export interface McpContentBlock {
  type: string;
  [key: string]: unknown;
}

export interface McpPromptMessage {
  role: "user" | "assistant" | string;
  content:
    | { type: "text"; text: string }
    | { type: string; [key: string]: unknown };
}

export interface McpStreamWriter {
  /** Emit an MCP `notifications/message` log notification on the SSE stream. */
  log(level: string, data: unknown, logger?: string): void;
  /** Emit an MCP `notifications/progress` notification on the SSE stream. */
  progress(progress: number, total?: number, message?: string): void;
  /** Emit any custom JSON-RPC 2.0 notification on the SSE stream. */
  notify(method: string, params?: unknown): void;
  /** Emit a raw JSON-RPC payload frame on the SSE stream. */
  send(rpcPayload: unknown): void;
}

export interface McpResponseValue {
  readonly [MCP_RESPONSE_TAG]: true;
  readonly kind:
    | "text"
    | "json"
    | "content"
    | "error"
    | "rpc_error"
    | "resource_text"
    | "resource_blob"
    | "prompt"
    | "raw_result";
  readonly text?: string;
  readonly structuredContent?: unknown;
  readonly content?: McpContentBlock[];
  readonly isError?: boolean;
  readonly code?: number;
  readonly message?: string;
  readonly data?: unknown;
  readonly uri?: string;
  readonly blob?: string;
  readonly mimeType?: string;
  readonly messages?: McpPromptMessage[];
  readonly description?: string;
  readonly rawResult?: unknown;
}

export type McpStreamCallback = (
  stream: McpStreamWriter
) => Promise<McpResponseValue | void> | McpResponseValue | void;

export interface McpStreamResponseValue {
  readonly [MCP_STREAM_TAG]: true;
  readonly callback: McpStreamCallback;
}

export type McpResolverReturn =
  | McpResponseValue
  | McpStreamResponseValue
  | Response
  | HandlerResponse
  | null
  | undefined
  | void;

export type McpResolver = (
  info: McpRequestInfo
) =>
  | McpResolverReturn
  | Promise<McpResolverReturn>
  | Generator<McpResolverReturn, McpResolverReturn, unknown>
  | AsyncGenerator<McpResolverReturn, McpResolverReturn, unknown>;

/** Resolver of `mcp.resource`, where a URI is always present. */
export type McpResourceResolver = (
  info: McpRequestInfo & { readonly uri: string }
) => ReturnType<McpResolver>;

export interface McpHandlerOptions {
  /** Deactivate after first successful match. */
  once?: boolean;
  /** Match at most `times` requests before deactivating. */
  times?: number;
  /** Optional explicit mock ID for `server.verify(id, ...)`. */
  id?: string;
  /** Optional capability description surfaced in `tools/list`, `resources/list`, `prompts/list`. */
  description?: string;
  /** Optional human title surfaced in `tools/list`. */
  title?: string;
  /** Optional display name for resources/templates. */
  name?: string;
  /** Optional MIME type for resources/templates. */
  mimeType?: string;
  /** Optional JSON Schema `inputSchema` for tools. */
  inputSchema?: Record<string, unknown>;
  /** Optional JSON Schema `outputSchema` for tools. */
  outputSchema?: Record<string, unknown>;
  /** Optional prompt argument metadata surfaced in `prompts/list`. */
  arguments?: Array<{
    name: string;
    description?: string;
    required?: boolean;
  }>;
}

/**
 * Convenience builders for MCP JSON-RPC tool, resource, prompt, error, and
 * streaming SSE responses.
 */
export const McpResponse = {
  /** Tool call text response (`content: [{ type: "text", text }]`). */
  text(text: string): McpResponseValue {
    return { [MCP_RESPONSE_TAG]: true, kind: "text", text };
  },

  /** Tool call structured JSON response (`structuredContent` + JSON text block). */
  json<T = unknown>(data: T): McpResponseValue {
    return { [MCP_RESPONSE_TAG]: true, kind: "json", structuredContent: data };
  },

  /** Tool call response with explicit MCP content blocks. */
  content(blocks: McpContentBlock[]): McpResponseValue {
    return { [MCP_RESPONSE_TAG]: true, kind: "content", content: blocks };
  },

  /** Tool execution error (`isError: true`). */
  error(message: string): McpResponseValue {
    return {
      [MCP_RESPONSE_TAG]: true,
      kind: "error",
      text: message,
      isError: true,
    };
  },

  /** JSON-RPC 2.0 protocol error (`error: { code, message, data? }`). */
  rpcError(code: number, message: string, data?: unknown): McpResponseValue {
    return {
      [MCP_RESPONSE_TAG]: true,
      kind: "rpc_error",
      code,
      message,
      data,
    };
  },

  /** Resource UTF-8 text response (`contents: [{ uri, mimeType?, text }]`). */
  resourceText(
    uri: string,
    text: string,
    mimeType?: string
  ): McpResponseValue {
    return {
      [MCP_RESPONSE_TAG]: true,
      kind: "resource_text",
      uri,
      text,
      mimeType,
    };
  },

  /** Resource base64 binary blob response (`contents: [{ uri, mimeType?, blob }]`). */
  resourceBlob(
    uri: string,
    blobBase64: string,
    mimeType?: string
  ): McpResponseValue {
    return {
      [MCP_RESPONSE_TAG]: true,
      kind: "resource_blob",
      uri,
      blob: blobBase64,
      mimeType,
    };
  },

  /** Prompt response (`messages: [...], description?`). */
  prompt(
    messages: McpPromptMessage[],
    description?: string
  ): McpResponseValue {
    return {
      [MCP_RESPONSE_TAG]: true,
      kind: "prompt",
      messages,
      description,
    };
  },

  /** Raw JSON-RPC `result` escape hatch for custom MCP methods. */
  rawResult(result: unknown): McpResponseValue {
    return { [MCP_RESPONSE_TAG]: true, kind: "raw_result", rawResult: result };
  },

  /**
   * Ask the client for something before answering (MCP `2026-07-28`). It sends
   * the request again with its answers in `info.rpcParams.inputResponses`, under
   * the same keys, and `state` in `info.rpcParams.requestState`.
   */
  inputRequired(
    requests: Record<string, { method: string; params?: unknown }>,
    state?: string
  ): McpResponseValue {
    return {
      [MCP_RESPONSE_TAG]: true,
      kind: "raw_result",
      rawResult: {
        resultType: "input_required",
        inputRequests: requests,
        ...(state === undefined ? {} : { requestState: state }),
      },
    };
  },

  /**
   * Stream MCP `notifications/message` (logs), `notifications/progress`, and
   * custom notifications over Streamable HTTP SSE before resolving to the
   * final JSON-RPC response frame.
   */
  stream(callback: McpStreamCallback): McpStreamResponseValue {
    return { [MCP_STREAM_TAG]: true, callback };
  },
};

function isMcpResponseValue(v: unknown): v is McpResponseValue {
  return (
    typeof v === "object" &&
    v !== null &&
    (v as Record<PropertyKey, unknown>)[MCP_RESPONSE_TAG] === true
  );
}

function isMcpStreamResponseValue(v: unknown): v is McpStreamResponseValue {
  return (
    typeof v === "object" &&
    v !== null &&
    (v as Record<PropertyKey, unknown>)[MCP_STREAM_TAG] === true
  );
}

/** The revision of MCP that has no sessions. */
const STATELESS_VERSION = "2026-07-28";

/** What `2026-07-28` requires of every result, unless the handler said it. */
function renderMcpRpcEnvelope(
  info: McpRequestInfo,
  val: McpResponseValue
): Record<string, unknown> {
  const envelope = renderEnvelope(info, val);
  if (info.protocolVersion !== STATELESS_VERSION || !envelope.result) return envelope;
  const result: Record<string, unknown> = {
    resultType: "complete",
    ...(envelope.result as Record<string, unknown>),
  };
  if (result.resultType === "complete" && info.method === "resources/read") {
    result.ttlMs ??= 0;
    result.cacheScope ??= "private";
  }
  return { ...envelope, result };
}

function renderEnvelope(info: McpRequestInfo, val: McpResponseValue): Record<string, unknown> {
  const id = info.id ?? null;

  if (val.kind === "rpc_error") {
    const error: Record<string, unknown> = {
      code: val.code ?? -32000,
      message: val.message ?? "MCP error",
    };
    if (val.data !== undefined) {
      error.data = val.data;
    }
    return { jsonrpc: "2.0", id, error };
  }

  if (val.kind === "raw_result") {
    return { jsonrpc: "2.0", id, result: val.rawResult ?? {} };
  }

  if (val.kind === "resource_text" || val.kind === "resource_blob") {
    const item: Record<string, unknown> = {
      uri: val.uri ?? info.uri ?? "",
    };
    if (val.mimeType !== undefined) {
      item.mimeType = val.mimeType;
    }
    if (val.kind === "resource_text") {
      item.text = val.text ?? "";
    } else {
      item.blob = val.blob ?? "";
    }
    return { jsonrpc: "2.0", id, result: { contents: [item] } };
  }

  if (val.kind === "prompt") {
    const result: Record<string, unknown> = {
      messages: val.messages ?? [],
    };
    if (val.description !== undefined) {
      result.description = val.description;
    }
    return { jsonrpc: "2.0", id, result };
  }

  if (val.kind === "json") {
    const serialized = JSON.stringify(val.structuredContent ?? null);
    return {
      jsonrpc: "2.0",
      id,
      result: {
        content: [{ type: "text", text: serialized }],
        structuredContent: val.structuredContent,
      },
    };
  }

  if (val.kind === "content") {
    const result: Record<string, unknown> = {
      content: val.content ?? [],
    };
    if (val.isError) {
      result.isError = true;
    }
    return { jsonrpc: "2.0", id, result };
  }

  // "text" or "error"
  const result: Record<string, unknown> = {
    content: [{ type: "text", text: val.text ?? "" }],
  };
  if (val.isError) {
    result.isError = true;
  }
  return { jsonrpc: "2.0", id, result };
}

function buildSessionHeaders(info: McpRequestInfo): Record<string, string> {
  const headers: Record<string, string> = {};
  if (info.sessionId && info.protocolVersion !== STATELESS_VERSION) {
    headers["mcp-session-id"] = info.sessionId;
  }
  if (info.protocolVersion && info.protocolVersion !== STATELESS_VERSION) {
    headers["mcp-protocol-version"] = info.protocolVersion;
  }
  return headers;
}

const textEncoder = new TextEncoder();

function encodeSseFrame(payload: unknown): Uint8Array {
  return textEncoder.encode(
    `event: message\ndata: ${JSON.stringify(payload)}\n\n`
  );
}

const LOG_LEVELS = [
  "debug",
  "info",
  "notice",
  "warning",
  "error",
  "critical",
  "alert",
  "emergency",
];

/** `2026-07-28` sends log messages only to requests that name a level. */
function wantsLog(info: McpRequestInfo, level: string): boolean {
  if (info.protocolVersion !== STATELESS_VERSION) return true;
  const least = info.rpcParams?._meta?.["io.modelcontextprotocol/logLevel"];
  if (least === undefined) return false;
  const at = LOG_LEVELS.indexOf(level);
  return at < 0 || at >= LOG_LEVELS.indexOf(least);
}

function buildMcpStreamResponse(
  info: McpRequestInfo,
  callback: McpStreamCallback
): Response {
  const progressToken = info.progressToken;
  const sessionHeaders = buildSessionHeaders(info);

  const readable = new ReadableStream<Uint8Array>({
    async start(controller) {
      const enqueue = (payload: unknown) => {
        controller.enqueue(encodeSseFrame(payload));
      };

      const writer: McpStreamWriter = {
        log(level: string, data: unknown, logger?: string) {
          if (!wantsLog(info, level)) return;
          const params: Record<string, unknown> = { level, data };
          if (logger !== undefined) {
            params.logger = logger;
          }
          enqueue({
            jsonrpc: "2.0",
            method: "notifications/message",
            params,
          });
        },
        progress(progress: number, total?: number, message?: string) {
          const params: Record<string, unknown> = {
            progressToken: progressToken ?? "default",
            progress,
          };
          if (total !== undefined) {
            params.total = total;
          }
          if (message !== undefined) {
            params.message = message;
          }
          enqueue({
            jsonrpc: "2.0",
            method: "notifications/progress",
            params,
          });
        },
        notify(method: string, params?: unknown) {
          const msg: Record<string, unknown> = { jsonrpc: "2.0", method };
          if (params !== undefined) {
            msg.params = params;
          }
          enqueue(msg);
        },
        send(rpcPayload: unknown) {
          enqueue(rpcPayload);
        },
      };

      try {
        const finalVal = await callback(writer);
        if (finalVal && isMcpResponseValue(finalVal)) {
          enqueue(renderMcpRpcEnvelope(info, finalVal));
        }
        controller.close();
      } catch (err) {
        controller.error(err);
      }
    },
  });

  return new Response(readable, {
    status: 200,
    headers: {
      "content-type": "text/event-stream; charset=utf-8",
      "cache-control": "no-cache",
      ...sessionHeaders,
    },
  });
}

async function normalizeMcpResult(
  info: McpRequestInfo,
  result: unknown,
  forceBuffer = false
): Promise<HandlerResponse | null> {
  if (result === undefined || result === null) {
    return null; // MSW fall-through
  }
  if (isPassthrough(result)) {
    return { headers: { [PASSTHROUGH_HEADER]: "1" } };
  }
  if (isMcpStreamResponseValue(result)) {
    const resp = buildMcpStreamResponse(info, result.callback);
    return normalizeResult(resp, forceBuffer);
  }
  if (isMcpResponseValue(result)) {
    const envelope = renderMcpRpcEnvelope(info, result);
    const missing =
      info.protocolVersion === STATELESS_VERSION && result.kind === "rpc_error" && result.code === -32601;
    return {
      status: missing ? 404 : 200,
      headers: {
        "content-type": "application/json",
        ...buildSessionHeaders(info),
      },
      body: JSON.stringify(envelope),
    };
  }
  return normalizeResult(result, forceBuffer);
}

function isGeneratorFunction(fn: unknown): boolean {
  const name = (fn as { constructor?: { name?: string } })?.constructor?.name;
  return name === "GeneratorFunction" || name === "AsyncGeneratorFunction";
}

function wrapMcpResolver(
  resolver: McpResolver
): (info: McpRequestInfo) => Promise<HandlerResponse | null> {
  if (isGeneratorFunction(resolver)) {
    let iterator: Iterator<unknown> | AsyncIterator<unknown> | null = null;
    let lastValue: HandlerResponse | null = null;
    return async (info: McpRequestInfo) => {
      iterator ??= (
        resolver as (i: McpRequestInfo) => Iterator<unknown> | AsyncIterator<unknown>
      )(info);
      const step = await iterator.next();
      if (step.value !== undefined) {
        lastValue = await normalizeMcpResult(info, step.value, true);
        return lastValue;
      }
      return step.done ? lastValue : null;
    };
  }

  return async (info: McpRequestInfo) => {
    const raw = await resolver(info);
    return normalizeMcpResult(info, raw, false);
  };
}

function toNativeMcpOptions(
  options?: McpHandlerOptions
): NativeMcpHandlerOptions | undefined {
  if (!options) return undefined;
  return {
    once: options.once,
    times: options.times,
    id: options.id,
    description: options.description,
    title: options.title,
    name: options.name,
    mimeType: options.mimeType,
    inputSchema: options.inputSchema,
    outputSchema: options.outputSchema,
    arguments: options.arguments,
  };
}

export interface McpLink {
  tool(
    name: string | RegExp,
    resolver: McpResolver,
    options?: McpHandlerOptions
  ): RequestHandler;
  resource(
    uri: string,
    resolver: McpResourceResolver,
    options?: McpHandlerOptions
  ): RequestHandler;
  prompt(
    name: string | RegExp,
    resolver: McpResolver,
    options?: McpHandlerOptions
  ): RequestHandler;
  method(
    method: string | RegExp,
    resolver: McpResolver,
    options?: McpHandlerOptions
  ): RequestHandler;
}

function registerTool(
  name: string | RegExp,
  resolver: McpResolver,
  options?: McpHandlerOptions,
  endpoint?: string
): RequestHandler {
  const handler = nativeMcp.tool(
    name,
    wrapMcpResolver(resolver),
    toNativeMcpOptions(options),
    endpoint
  );
  registerCollected(handler);
  return handler;
}

function registerResource(
  uri: string,
  resolver: McpResolver,
  options?: McpHandlerOptions,
  endpoint?: string
): RequestHandler {
  const handler = nativeMcp.resource(
    uri,
    wrapMcpResolver(resolver),
    toNativeMcpOptions(options),
    endpoint
  );
  registerCollected(handler);
  return handler;
}

function registerPrompt(
  name: string | RegExp,
  resolver: McpResolver,
  options?: McpHandlerOptions,
  endpoint?: string
): RequestHandler {
  const handler = nativeMcp.prompt(
    name,
    wrapMcpResolver(resolver),
    toNativeMcpOptions(options),
    endpoint
  );
  registerCollected(handler);
  return handler;
}

function registerMethod(
  rpcMethod: string | RegExp,
  resolver: McpResolver,
  options?: McpHandlerOptions,
  endpoint?: string
): RequestHandler {
  const handler = nativeMcp.method(
    rpcMethod,
    wrapMcpResolver(resolver),
    toNativeMcpOptions(options),
    endpoint
  );
  registerCollected(handler);
  return handler;
}

/**
 * First-class MCP handler factories (`mcp.tool`, `mcp.resource`, `mcp.prompt`,
 * `mcp.method`, `mcp.link`).
 */
export const mcp = {
  tool: (
    name: string | RegExp,
    resolver: McpResolver,
    options?: McpHandlerOptions
  ): RequestHandler => registerTool(name, resolver, options),

  resource: (
    uri: string,
    resolver: McpResourceResolver,
    options?: McpHandlerOptions
  ): RequestHandler => registerResource(uri, resolver as McpResolver, options),

  prompt: (
    name: string | RegExp,
    resolver: McpResolver,
    options?: McpHandlerOptions
  ): RequestHandler => registerPrompt(name, resolver, options),

  method: (
    rpcMethod: string | RegExp,
    resolver: McpResolver,
    options?: McpHandlerOptions
  ): RequestHandler => registerMethod(rpcMethod, resolver, options),

  link(url: string): McpLink {
    return {
      tool: (name, resolver, options) =>
        registerTool(name, resolver, options, url),
      resource: (uri, resolver, options) =>
        registerResource(uri, resolver as McpResolver, options, url),
      prompt: (name, resolver, options) =>
        registerPrompt(name, resolver, options, url),
      method: (rpcMethod, resolver, options) =>
        registerMethod(rpcMethod, resolver, options, url),
    };
  },
};
