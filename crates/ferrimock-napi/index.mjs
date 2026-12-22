import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const nativeModule = require("./index.js");
export const {
  http,
  graphql,
  mcp,
  ai,
  fake,
  world,
  ws,
  sse,
  HttpResponse,
  FerrimockServer,
  RequestHandler,
  RequestInfo,
  GraphQLRequestInfo,
  McpRequestInfo,
  AiRequestInfo,
  SseClientHandle,
  WebSocketClientHandle,
  WebSocketServerHandle,
  services,
  checkMocks,
  checkMcpServer,
  checkAiEndpoint,
  checkAgainstLive,
  checkConformance,
  learnMachine,
  parseConfigFile,
  parseConfigString,
  discoverConfigFile,
} = nativeModule;
export default nativeModule;
