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
  /** Until the first token: `"30ms"`. */
  ttft?: string;
  /** From one token to the next. */
  interToken?: string;
  tokensPerSec?: number;
  /** At most so much more for each, by the seed. */
  jitter?: string;
  seed?: number;
  chunkBy?: "word" | "char" | { fixedChars: number } | { explicit: string[] };
}

export interface AiUsageOptions {
  inputTokens?: number;
  outputTokens?: number;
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
  /** Of what the model thinks, as Anthropic signs it. */
  thinkingSignature?: string;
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

const respond = (made: string, ...args: unknown[]): AiResponseValue => ({
  [AI_RESPONSE_TAG]: true,
  // What is `undefined` is not there.
  config: nativeAi.respond(made, JSON.parse(JSON.stringify(args))),
});

/**
 * Answers of a model, in the wire format of whichever provider was asked: OpenAI
 * Chat, OpenAI Responses, Anthropic Messages or Google Gemini, in one piece or as
 * a stream. The options are those of `response: { ai }` in a mock file.
 */
export const AiResponse = {
  /** Text, streamed when the request asks for that. */
  text: (content: string, options?: AiResponseOptions) => respond("text", content, options),

  /** A call of one tool. */
  toolCall: (name: string, args: Record<string, unknown> | string = {}, options?: AiToolCallOptions) =>
    respond("toolCall", name, args, options),

  /** Calls of several tools at once. */
  toolCalls: (calls: AiToolCallSpec[], options?: AiResponseOptions) =>
    respond("toolCalls", calls, options),

  /** What the model thinks, and then what it says. */
  thinking: (reasoning: string, content: string, options?: AiResponseOptions) =>
    respond("thinking", reasoning, content, options),

  /** An error of the provider, at once or in the middle of a stream. */
  error: (fault: AiFaultOptions) => respond("error", fault),

  /** A stream, whatever the request asks for, of a text or of these tokens. */
  stream: (tokensOrContent: string | string[], options?: AiResponseOptions) =>
    respond("stream", tokensOrContent, options),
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
