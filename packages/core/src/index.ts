// Core interceptor
export { FerrimockInterceptor } from "./interceptor.js";
export type {
  ApplyOptions,
  CoverageReport,
  ExplainAttempt,
  ExplainCriterionOutcome,
  ExplainReport,
  ExplainRequest,
  HarLoadOptions,
  InterceptScope,
  ListedHandler,
  MatchedAction,
  MatchedResult,
  MockCallInfo,
  MockCoverage,
  Suggestion,
  SuggestionKind,
  UnhandledRequestStrategy,
  UnmatchedReport,
  UnmatchedRequest,
  UrlMatchingMode,
  VerifyExpectation,
} from "./interceptor.js";

// Standalone request resolution (MSW's getResponse/handleRequest)
export { getResponse, handleRequest, HttpMethods } from "./get-response.js";
export type { HandleRequestOptions } from "./get-response.js";

// MSW-compatible server (also exported from the ./node entry point)
export { setupServer } from "./node.js";
export type { SetupServerApi, ListenOptions } from "./node.js";

// Lifecycle events
export { LifecycleEvents } from "./events.js";
export type { LifecycleEventMap } from "./events.js";

// MSW-compatible utilities
export {
  delay,
  passthrough,
  bypass,
  cleanUrl,
  matchRequestUrl,
} from "./msw-compat.js";
export type { PathParams } from "./msw-compat.js";

// MSW-compatible Response subclass
export { HttpResponse } from "./http-response.js";
export type { StrictResponse } from "./http-response.js";

// Config
export { defineConfig, loadConfig } from "./config.js";
export type { FerrimockConfig } from "./config.js";

// Loader
export { loadMocksDir } from "./loader.js";

// Handler factories -- wrapped so CLI-style mock files (bare http.get
// calls) register under loadMocksDir, with MSW resolver semantics
// (Response returns, generators, fall-through); see registration.ts
export { http, graphql, collectHandlers } from "./registration.js";
export type {
  GraphQLResolver,
  HttpHandlerFactory,
  HttpRequestInfo,
  HttpResolver,
  ResolverReturn,
  StrictRequest,
} from "./registration.js";

export {
  GraphQLSubscription,
  PassthroughSubscription,
} from "./graphql-subscription.js";
export type {
  GraphQLExecutionResult,
  GraphQLOperationName,
  GraphQLSubscriptionInfo,
  GraphQLSubscriptionResolver,
} from "./graphql-subscription.js";
export { HttpNetworkFrame, WebSocketNetworkFrame } from "./frames.js";
export type { NetworkFrame, UnhandledFrameStrategy } from "./frames.js";

// First-class MCP (Model Context Protocol) handlers & McpResponse builders
export { mcp, McpResponse } from "./mcp.js";
export type {
  McpContentBlock,
  McpHandlerOptions,
  McpLink,
  McpPromptMessage,
  McpResolver,
  McpResourceResolver,
  McpResolverReturn,
  McpResponseValue,
  McpStreamCallback,
  McpStreamResponseValue,
  McpStreamWriter,
} from "./mcp.js";

// First-class AI / LLM handlers & AiResponse builders
export { ai, AiResponse } from "./ai.js";
export type {
  AiCadenceOptions,
  AiFaultKind,
  AiFaultOptions,
  AiHandlerOptions,
  AiMatchFilter,
  AiRateLimitOptions,
  AiResolver,
  AiResolverReturn,
  AiResponseOptions,
  AiResponseValue,
  AiToolCallOptions,
  AiToolCallSpec,
  AiUsageOptions,
} from "./ai.js";

// WebSocket interception (MSW's `ws` namespace)
export { ws, WebSocketHandler } from "./ws.js";
export type {
  WebSocketClientConnectionProtocol,
  WebSocketConnection,
  WebSocketLink,
} from "./ws.js";
export type { WebSocketData } from "@mswjs/interceptors/WebSocket";

// Server-Sent Events (MSW's `sse` namespace)
export { sse, ServerSentEventClient, ServerSentEventServer } from "./sse.js";
export type {
  ServerSentEventMessage,
  ServerSentEventResolverInfo,
} from "./sse.js";
export type { EventSourceLike } from "./event-source.js";

// Formal verification types
export type {
  AiStreamProtocol,
  CheckAgainstOptions,
  CheckAiOptions,
  CheckCategory,
  CheckConformanceOptions,
  CheckFinding,
  CheckHeadersInput,
  CheckMcpOptions,
  CheckOptions,
  CheckEvidence,
  CheckProof,
  CheckReport,
  CheckSeverity,
  CheckSummaryCounts,
  CheckVerdict,
  ConcreteRequest,
  Counterexample,
  DiffMode,
  ReproFormat,
  LearnedMachine,
  LearnMachineOptions,
  ServiceCheckOptions,
  TraceStep,
} from "./check.js";

// Ferrimock-native surface (fake data, entity world, embedded server, services)
export { fake, FerrimockServer } from "@ferrimock/node";
export { machine } from "./machine.js";
export type { Fired, MachineCoverage, MachineOptions, StateOptions, States } from "./machine.js";
export { presign, presignForm } from "./uploads.js";
export type { PresignFormOptions, PresignOptions } from "./uploads.js";
export { serve, world } from "./world.js";
export type {
  Entities,
  EntityCollection,
  EntityField,
  EntityPage,
  EntityQuery,
  EntitySchema,
  EntityTypes,
  ServeBehaviour,
  ServeOperation,
  ServeActionOptions,
  ServeOperationOptions,
  ServeOptions,
  WorldOptions,
} from "./world.js";
export { services } from "./services.js";
export type {
  ConsolidateOptions,
  ConsolidateResult,
  DeclarativeProfile,
  FakeDataOptions,
  FakeFile,
  FakeFileOptions,
  FakeImageFormat,
  FakeImageItem,
  FakeImageKind,
  FakeImageOptions,
  FakeImageResult,
  FakePdfItem,
  LearnedEntity,
  LearnedOperation,
  LearnOptions,
  LearnResult,
  FakePdfOptions,
  FakePdfPageSize,
  FakePdfPreset,
  FakePdfResult,
  GeneratorInfo,
  PlaceholderRule,
} from "./services.js";

export type {
  RequestHandler,
  RequestHandlerOptions,
  RequestInfo,
  GraphQLRequestInfo,
  McpRequestInfo,
  AiRequestInfo,
  AiToolResultJs,
  HandlerResponse,
  HandlerResponseInit,
} from "@ferrimock/node";
