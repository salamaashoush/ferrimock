/**
 * Typed wrapper over `@ferrimock/node`'s `services` namespace, adding
 * formal verification via `services.check(options)`.
 */

import { checkMocks, services as nativeServices } from "@ferrimock/node";
import type { CheckReport, ServiceCheckOptions } from "./check.js";

/**
 * Ferrimock offline/file-based services (`validate`, `convert`, `consolidate`,
 * `format`, `check`, etc.).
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
};
