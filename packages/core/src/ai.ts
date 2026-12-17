/**
 * First-class AI / LLM handler DSL (`ai.openai.{chat, responses}`,
 * `ai.anthropic.messages`, `ai.gemini.generate`) & `AiResponse` builders.
 *
 * Handlers return protocol-agnostic `AiResponse.*` payloads; the Rust protocol
 * drivers (`ferrimock::ai`) render wire-accurate OpenAI Chat, OpenAI Responses,
 * Anthropic Messages, and Google Gemini responses in BOTH `stream: false` JSON
 * and `stream: true` live `ReadableStream` SSE modes!
 */

import {
  ai as nativeAi,
  type AiHandlerOptions as NativeAiHandlerOptions,
  type AiMatchFilter as NativeAiMatchFilter,
  type AiRequestInfo,
  type HandlerResponse,
  type RequestHandler,
} from "@ferrimock/node";
import { isPassthrough, PASSTHROUGH_HEADER } from "./msw-compat.js";
import { normalizeResult, registerCollected } from "./registration.js";

const AI_RESPONSE_MARKER_HEADER = "x-ferrimock-ai-response";
const AI_RESPONSE_TAG = Symbol.for("ferrimock.aiResponse");

export interface AiCadenceOptions {
  ttftMs?: number;
  interTokenMs?: number;
  tokensPerSec?: number;
  jitterMs?: number;
  seed?: number;
  chunkBy?: "word" | "char" | { fixedChars: number };
}

export interface AiUsageOptions {
  promptTokens?: number;
  completionTokens?: number;
  reasoningTokens?: number;
}

export interface AiRateLimitOptions {
  limitRequests?: number;
  remainingRequests?: number;
  resetRequests?: string;
  limitTokens?: number;
  remainingTokens?: number;
  resetTokens?: string;
  requestId?: string;
}

export interface AiResponseOptions {
  model?: string;
  stream?: "auto" | boolean;
  finishReason?: string;
  usage?: AiUsageOptions;
  cadence?: AiCadenceOptions;
  rateLimit?: AiRateLimitOptions;
}

export interface AiToolCallSpec {
  id?: string;
  name: string;
  arguments?: Record<string, unknown> | string;
  argumentChunkChars?: number;
}

export interface AiToolCallOptions extends AiResponseOptions {
  id?: string;
  argumentChunkChars?: number;
}

export interface AiThinkingOptions extends AiResponseOptions {
  signature?: string;
}

export type AiFaultKind =
  | "rate_limit"
  | "context_length"
  | "overloaded"
  | "server_error"
  | "abort"
  | "mid_stream_error";

export interface AiFaultOptions extends AiResponseOptions {
  kind: AiFaultKind;
  rate?: number;
  status?: number;
  message?: string;
  code?: string;
  errorType?: string;
  retryAfter?: number;
  afterTokens?: number;
  content?: string;
}

export interface AiResponseValue {
  readonly [AI_RESPONSE_TAG]: true;
  readonly config: Record<string, unknown>;
}

export interface AiMatchFilter {
  model?: string;
  prompt?: string;
  system?: string;
  toolResult?: string;
  hasToolResult?: boolean;
  stream?: boolean;
  url?: string;
}

export interface AiHandlerOptions {
  once?: boolean;
  times?: number;
  id?: string;
  url?: string;
}

export type AiResolverReturn =
  | AiResponseValue
  | Response
  | HandlerResponse
  | null
  | undefined
  | void;

export type AiResolver = (
  info: AiRequestInfo
) =>
  | AiResolverReturn
  | Promise<AiResolverReturn>
  | Generator<AiResolverReturn, AiResolverReturn, unknown>
  | AsyncGenerator<AiResolverReturn, AiResolverReturn, unknown>;

function buildCommonConfig(opts?: AiResponseOptions): Record<string, unknown> {
  const cfg: Record<string, unknown> = {};
  if (!opts) return cfg;
  if (opts.model !== undefined) cfg.model = opts.model;
  if (opts.stream !== undefined) cfg.stream = opts.stream;
  if (opts.finishReason !== undefined) cfg.finish_reason = opts.finishReason;
  if (opts.usage) {
    cfg.usage = {
      prompt_tokens: opts.usage.promptTokens,
      completion_tokens: opts.usage.completionTokens,
      reasoning_tokens: opts.usage.reasoningTokens,
    };
  }
  if (opts.cadence) {
    const cad: Record<string, unknown> = {};
    if (opts.cadence.ttftMs !== undefined) cad.ttft = opts.cadence.ttftMs;
    if (opts.cadence.interTokenMs !== undefined) {
      cad.inter_token = opts.cadence.interTokenMs;
    }
    if (opts.cadence.tokensPerSec !== undefined) {
      cad.tokens_per_sec = opts.cadence.tokensPerSec;
    }
    if (opts.cadence.jitterMs !== undefined) cad.jitter = opts.cadence.jitterMs;
    if (opts.cadence.seed !== undefined) cad.seed = opts.cadence.seed;
    if (opts.cadence.chunkBy !== undefined) {
      if (typeof opts.cadence.chunkBy === "string") {
        cad.chunk_by = opts.cadence.chunkBy;
      } else {
        cad.chunk_by = { fixed_chars: opts.cadence.chunkBy.fixedChars };
      }
    }
    cfg.cadence = cad;
  }
  if (opts.rateLimit) {
    cfg.rate_limit = {
      limit_requests: opts.rateLimit.limitRequests,
      remaining_requests: opts.rateLimit.remainingRequests,
      reset_requests: opts.rateLimit.resetRequests,
      limit_tokens: opts.rateLimit.limitTokens,
      remaining_tokens: opts.rateLimit.remainingTokens,
      reset_tokens: opts.rateLimit.resetTokens,
      request_id: opts.rateLimit.requestId,
    };
  }
  return cfg;
}

function makeAiResponse(config: Record<string, unknown>): AiResponseValue {
  return { [AI_RESPONSE_TAG]: true, config };
}

/**
 * Protocol-agnostic AI / LLM response builders rendered into exact OpenAI Chat,
 * OpenAI Responses, Anthropic Messages, or Google Gemini wire formats (buffered
 * JSON or live SSE streams).
 */
export const AiResponse = {
  /** Assistant text response (auto-streams SSE when request asks for streaming). */
  text(content: string, options?: AiResponseOptions): AiResponseValue {
    return makeAiResponse({
      ...buildCommonConfig(options),
      content,
    });
  },

  /** Single tool / function call response. */
  toolCall(
    name: string,
    args: Record<string, unknown> | string = {},
    options?: AiToolCallOptions
  ): AiResponseValue {
    return makeAiResponse({
      ...buildCommonConfig(options),
      tool_calls: [
        {
          id: options?.id,
          name,
          arguments: args,
          argument_chunk_chars: options?.argumentChunkChars,
        },
      ],
    });
  },

  /** Parallel multi-tool / function call response. */
  toolCalls(
    calls: AiToolCallSpec[],
    options?: AiResponseOptions
  ): AiResponseValue {
    return makeAiResponse({
      ...buildCommonConfig(options),
      tool_calls: calls.map((c) => ({
        id: c.id,
        name: c.name,
        arguments: c.arguments ?? {},
        argument_chunk_chars: c.argumentChunkChars,
      })),
    });
  },

  /** Assistant response with reasoning / extended thinking plus final text. */
  thinking(
    reasoning: string,
    content: string,
    options?: AiThinkingOptions
  ): AiResponseValue {
    const cfg = buildCommonConfig(options);
    cfg.reasoning = reasoning;
    cfg.content = content;
    if (options?.signature !== undefined) {
      cfg.thinking_signature = options.signature;
    }
    return makeAiResponse(cfg);
  },

  /** Upfront or mid-stream provider error / fault injection. */
  error(fault: AiFaultOptions): AiResponseValue {
    const cfg = buildCommonConfig(fault);
    if (fault.content !== undefined) {
      cfg.content = fault.content;
    }
    cfg.fault = {
      kind: fault.kind,
      rate: fault.rate,
      status: fault.status,
      message: fault.message,
      code: fault.code,
      error_type: fault.errorType,
      retry_after: fault.retryAfter,
      after_tokens: fault.afterTokens,
    };
    return makeAiResponse(cfg);
  },

  /** Force live SSE streaming with explicit tokens or text content. */
  stream(
    tokensOrContent: string | string[],
    options?: AiResponseOptions
  ): AiResponseValue {
    const cfg = buildCommonConfig(options);
    cfg.stream = true;
    if (Array.isArray(tokensOrContent)) {
      cfg.tokens = tokensOrContent;
    } else {
      cfg.content = tokensOrContent;
    }
    return makeAiResponse(cfg);
  },
};

function isAiResponseValue(v: unknown): v is AiResponseValue {
  return (
    typeof v === "object" &&
    v !== null &&
    (v as Record<PropertyKey, unknown>)[AI_RESPONSE_TAG] === true
  );
}

async function normalizeAiResult(
  result: unknown,
  forceBuffer = false
): Promise<HandlerResponse | null> {
  if (result === undefined || result === null) {
    return null; // MSW fall-through
  }
  if (isPassthrough(result)) {
    return { headers: { [PASSTHROUGH_HEADER]: "1" } };
  }
  if (isAiResponseValue(result)) {
    return {
      status: 200,
      headers: {
        [AI_RESPONSE_MARKER_HEADER]: "1",
        "content-type": "application/json",
      },
      body: JSON.stringify(result.config),
    };
  }
  return normalizeResult(result, forceBuffer);
}

function isGeneratorFunction(fn: unknown): boolean {
  const name = (fn as { constructor?: { name?: string } })?.constructor?.name;
  return name === "GeneratorFunction" || name === "AsyncGeneratorFunction";
}

function wrapAiResolver(
  resolver: AiResolver
): (info: AiRequestInfo) => Promise<HandlerResponse | null> {
  if (isGeneratorFunction(resolver)) {
    let iterator: Iterator<unknown> | AsyncIterator<unknown> | null = null;
    let lastValue: HandlerResponse | null = null;
    return async (info: AiRequestInfo) => {
      iterator ??= (
        resolver as (i: AiRequestInfo) => Iterator<unknown> | AsyncIterator<unknown>
      )(info);
      const step = await iterator.next();
      if (step.value !== undefined) {
        lastValue = await normalizeAiResult(step.value, true);
        return lastValue;
      }
      return step.done ? lastValue : null;
    };
  }

  return async (info: AiRequestInfo) => {
    const raw = await resolver(info);
    return normalizeAiResult(raw, false);
  };
}

function toNativeFilter(
  filter?: AiMatchFilter
): NativeAiMatchFilter | undefined {
  if (!filter) return undefined;
  return {
    model: filter.model,
    prompt: filter.prompt,
    system: filter.system,
    toolResult: filter.toolResult,
    hasToolResult: filter.hasToolResult,
    stream: filter.stream,
    url: filter.url,
  };
}

function toNativeOptions(
  options?: AiHandlerOptions
): NativeAiHandlerOptions | undefined {
  if (!options) return undefined;
  return {
    once: options.once,
    times: options.times,
    id: options.id,
    url: options.url,
  };
}

type NativeAiFactory = (
  filter: NativeAiMatchFilter | undefined | null,
  handler: (info: AiRequestInfo) => Promise<HandlerResponse | null>,
  options?: NativeAiHandlerOptions | null
) => RequestHandler;

interface AiEndpointFactory {
  (resolver: AiResolver, options?: AiHandlerOptions): RequestHandler;
  (
    filter: AiMatchFilter,
    resolver: AiResolver,
    options?: AiHandlerOptions
  ): RequestHandler;
}

function makeEndpointFactory(nativeFactory: NativeAiFactory): AiEndpointFactory {
  return ((
    first: AiResolver | AiMatchFilter,
    second?: AiResolver | AiHandlerOptions,
    third?: AiHandlerOptions
  ): RequestHandler => {
    let filter: AiMatchFilter | undefined;
    let resolver: AiResolver;
    let options: AiHandlerOptions | undefined;

    if (typeof first === "function") {
      resolver = first;
      options = second as AiHandlerOptions | undefined;
    } else {
      filter = first;
      resolver = second as AiResolver;
      options = third;
    }

    const handler = nativeFactory(
      toNativeFilter(filter),
      wrapAiResolver(resolver),
      toNativeOptions(options)
    );
    registerCollected(handler);
    return handler;
  }) as AiEndpointFactory;
}

/**
 * First-class AI / LLM handler factories:
 * - `ai.openai.chat(...)`
 * - `ai.openai.responses(...)`
 * - `ai.anthropic.messages(...)`
 * - `ai.gemini.generate(...)`
 */
export const ai = {
  openai: {
    chat: makeEndpointFactory(nativeAi.openaiChat),
    responses: makeEndpointFactory(nativeAi.openaiResponses),
  },
  anthropic: {
    messages: makeEndpointFactory(nativeAi.anthropicMessages),
  },
  gemini: {
    generate: makeEndpointFactory(nativeAi.geminiGenerate),
  },
};
