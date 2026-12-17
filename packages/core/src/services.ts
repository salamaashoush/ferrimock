/**
 * Typed wrapper over `@ferrimock/node`'s `services` namespace, adding
 * formal verification via `services.check`, `services.checkMcp`,
 * `services.checkAi`, and `services.checkAgainst`.
 */

import {
  checkAgainstLive,
  checkAiEndpoint,
  checkMcpServer,
  checkMocks,
  services as nativeServices,
} from "@ferrimock/node";
import type {
  CheckAgainstOptions,
  CheckAiOptions,
  CheckMcpOptions,
  CheckReport,
  ServiceCheckOptions,
} from "./check.js";

/**
 * Ferrimock offline/file-based & live verification services (`validate`,
 * `convert`, `consolidate`, `format`, `check`, `checkMcp`, `checkAi`,
 * `checkAgainst`, etc.).
 */
export const services = {
  ...nativeServices,

  /**
   * Formally verify declarative mock directories/files or offline HAR traces
   * using `ferrimock-verify`.
   */
  async check(options: ServiceCheckOptions = {}): Promise<CheckReport> {
    const json = await checkMocks(JSON.stringify(options));
    return JSON.parse(json) as CheckReport;
  },

  /**
   * Audit a live Streamable HTTP or stdio MCP server against MCP 2025-11-25 (`MCP-01..09`).
   */
  async checkMcp(options: CheckMcpOptions): Promise<CheckReport> {
    const json = await checkMcpServer(JSON.stringify(options));
    return JSON.parse(json) as CheckReport;
  },

  /**
   * Audit a live LLM streaming SSE endpoint (`openai_chat`, `openai_responses`,
   * `anthropic`, or `gemini`).
   */
  async checkAi(options: CheckAiOptions): Promise<CheckReport> {
    const json = await checkAiEndpoint(JSON.stringify(options));
    return JSON.parse(json) as CheckReport;
  },

  /**
   * Run live differential refinement, contract validation, and optional concurrent
   * linearizability checks against a live target URL.
   */
  async checkAgainst(options: CheckAgainstOptions): Promise<CheckReport> {
    const json = await checkAgainstLive(JSON.stringify(options));
    return JSON.parse(json) as CheckReport;
  },
};
