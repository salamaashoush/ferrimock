/**
 * Typed wrapper over `@ferrimock/node`'s `services` namespace, adding
 * typed declarative consolidation profiles, unified fake data/image/PDF
 * generation, and formal verification via `services.check`, `services.checkMcp`,
 * `services.checkAi`, `services.checkAgainst`, `services.checkConformance`, and
 * `services.learnMachine`.
 */

import {
  checkAgainstLive,
  checkAiEndpoint,
  checkConformance,
  checkMcpServer,
  checkMocks,
  learnMachine,
  services as nativeServices,
} from "@ferrimock/node";
import type {
  CheckAgainstOptions,
  CheckAiOptions,
  CheckConformanceOptions,
  CheckMcpOptions,
  CheckReport,
  LearnedMachine,
  LearnMachineOptions,
  ServiceCheckOptions,
} from "./check.js";

/** Rule classifying a path segment following `afterSegment` into a named placeholder. */
export interface PlaceholderRule {
  /** Preceding path segment (e.g. `"files"` matches `/files/<segment>`). */
  afterSegment: string;
  /** Placeholder name without braces (e.g. `"file_id"` produces `{file_id}`). */
  placeholderName: string;
  /** Optional regex that the segment must match to be classified by this rule. */
  idPattern?: string;
}

/**
 * Serializable, data-driven consolidation profile accepted by `services.consolidate`.
 */
export interface DeclarativeProfile {
  /** Optional profile name reported in diagnostics (defaults to `"declarative"`). */
  name?: string;
  /** Path segments to keep literal (never treated as IDs), e.g. `["2.0", "v2"]`. */
  literalSegments?: string[];
  /** Segment-context rules naming placeholders that follow a specific segment. */
  placeholderRules?: PlaceholderRule[];
  /** Field name or dot-separated path -> semantic type override (e.g. `"doc_ref": "uuid"`). */
  fieldTypeOverrides?: Record<string, string>;
  /** Hostnames whose URLs serve file downloads (matches exact host or subdomains). */
  downloadHosts?: string[];
  /** Additional pagination field names (bare names or `role:name` such as `"next:continuation"`). */
  paginationFields?: string[];
  /** Field names or dot-separated paths whose values are redacted during consolidation. */
  redactFields?: string[];
  /** Replacement value emitted for redacted fields (defaults to `"[REDACTED]"`). */
  redactReplacement?: string;
}

export interface ConsolidateOptions {
  /** Input mock collection or HAR file path. */
  input: string;
  /** Output format: `"json"` (default) or `"yaml"`. */
  format?: "json" | "yaml" | (string & {});
  /** Minimum similar requests required to form a pattern (default: `3`). */
  minPattern?: number;
  /** Enable template extraction (default: `true`). */
  enableTemplates?: boolean;
  /** Generalize lone recordings instead of reproducing them verbatim (default: `false`). */
  generalize?: boolean;
  /** Inline declarative consolidation profile (object, JSON string, or YAML string). */
  profile?: DeclarativeProfile | string;
  /** Explicit JSON or YAML string for a declarative profile (alias for `profile`). */
  profileJson?: string;
  /** Path to a JSON or YAML declarative consolidation profile file. */
  profilePath?: string;
}

export interface ConsolidateResult {
  content: string;
  mocksBefore: number;
  mocksAfter: number;
  inputSize: number;
  outputSize: number;
}

export interface LearnOptions {
  /** Recorded sessions and HAR files, or directories with them. */
  recordings: string[];
  /** Directory to write the files into. Left out, none are written. */
  output?: string;
  /** Name of the files, instead of one made from the host. */
  name?: string;
  /** Learn the traffic to these hosts and their subdomains only. */
  domains?: string[];
  /** Write over files that were changed since they were learned. */
  force?: boolean;
}

export interface LearnedEntity {
  name: string;
  /** The field that identifies one. */
  key: string;
  /** Records that were in the recording. */
  records: number;
  /** How many there are, with those that are made up. */
  count: number;
  /** Fields that refer to another entity, with its name. */
  links: Record<string, string>;
}

export interface LearnedOperation {
  method: string;
  path: string;
  /** Query parameters that it is only this for. */
  query?: string[];
  /** `"world"` remembers what is changed, `"recording"` answers the same each time. */
  answeredBy: "world" | "recording";
  does: "list" | "get" | "create" | "update" | "delete" | "action" | "other";
  entity?: string;
  requests: number;
  /** Requests that are answered as they were recorded. */
  right: number;
  /** Errors in the recording that nothing answers with now. */
  refused?: number;
  /** Why the world does not answer it. */
  reason?: string;
}

export interface LearnResult {
  report: {
    apis: {
      name: string;
      origin?: string;
      entities: LearnedEntity[];
      operations: LearnedOperation[];
    }[];
    /** Requests that were read. */
    requests: number;
    /** Requests that are part of a page and not of an API. */
    assets: number;
  };
  files: { name: string; content: Buffer }[];
  /** Where the files are, when they were written. */
  written: string[];
}

export interface FakeDataOptions {
  generator: string;
  count?: number;
  min?: number;
  max?: number;
  words?: number;
  length?: number;
}

export interface GeneratorInfo {
  name: string;
  category: string;
  description: string;
  example: string;
  params: string;
}

export type FakeImageKind =
  | "placeholder"
  | "avatar"
  | "gradient"
  | "mesh"
  | "checkerboard"
  | "noise"
  | "stripes"
  | "text"
  | "solid"
  | "plasma"
  | "photo"
  | "scan"
  | "chart"
  | "qr"
  | "barcode"
  | "identicon"
  | "screenshot"
  | "heatmap"
  | "waveform"
  | "map"
  | "blueprint"
  | (string & {});

export type FakeImageFormat = "png" | "jpeg" | "jpg" | (string & {});

export interface FakeImageOptions {
  /** Image kind (any of the 21 procedural image kinds). */
  imageType?: FakeImageKind;
  /** Shorthand alias for `imageType`. */
  type?: FakeImageKind;
  width?: number;
  height?: number;
  bgColor?: string;
  textColor?: string;
  text?: string;
  initials?: string;
  startColor?: string;
  endColor?: string;
  direction?: string;
  /** Output format: `"png"` (default) or `"jpeg"` / `"jpg"`. */
  imageFormat?: FakeImageFormat;
  /** Shorthand alias for `imageFormat`. */
  format?: FakeImageFormat;
  quality?: number;
  colored?: boolean;
  /** Detail octaves for `plasma`. */
  octaves?: number;
  /** Grid or module count for `qr`, `heatmap`, `identicon`, `scan`. */
  cells?: number;
  /** Row count for `heatmap`. */
  rows?: number;
  /** Chart shape for `chart`: `"bar"`, `"line"`, or `"area"`. */
  kind?: "bar" | "line" | "area" | (string & {});
  /** Data points for `chart`, digits for `barcode`. */
  points?: number;
  /** Seed string for `identicon`. */
  seed?: string;
  /** Dark chrome for `screenshot`. */
  dark?: boolean;
  /** Number of images to generate (clamped to >= 1). */
  count?: number;
}

export interface FakeImageItem {
  base64: string;
  mimeType: string;
}

export interface FakeImageResult extends FakeImageItem {
  /** All generated images (`length === Math.max(1, count ?? 1)`). */
  items: FakeImageItem[];
}

export type FakePdfPreset =
  | "plain"
  | "invoice"
  | "contract"
  | "report"
  | "letter"
  | "resume"
  | "payslip"
  | "statement"
  | "receipt"
  | "purchase-order"
  | "form"
  | "memo"
  | "newsletter"
  | "manual"
  | "certificate"
  | "timesheet"
  | "packing-slip"
  | "lab-report"
  | "nda"
  | "slides"
  | (string & {});

export type FakePdfPageSize =
  | "a4"
  | "letter"
  | "legal"
  | "a3"
  | "a5"
  | "tabloid"
  | (string & {});

export interface FakePdfOptions {
  /** Lower bound on pages; longer content flows past it. */
  pages?: number;
  text?: string;
  title?: string;
  /** Document preset (defaults to `"plain"`). */
  preset?: FakePdfPreset;
  /** Repeat the preset body to fill `pages` rather than padding blanks. */
  repeat?: boolean;
  paragraphs?: number;
  /** Tables to add, each formatted as `ROWSxCOLS` (e.g. `"6x3"`). */
  tables?: string[];
  /** Images to embed, each formatted as `WIDTHxHEIGHT` in pixels. */
  images?: string[];
  /** Charts to draw, each formatted as `KIND:POINTS` (e.g. `"bar:8"`). */
  charts?: string[];
  /** Bulleted lists, by item count. */
  lists?: number[];
  /** Label/value blocks, by pair count. */
  keyValues?: number[];
  callouts?: number;
  /** Newspaper columns, formatted as `COLUMNSxPARAGRAPHS`. */
  columns?: string;
  /** Paper size (defaults to `"a4"`). */
  pageSize?: FakePdfPageSize;
  /** `"portrait"` or `"landscape"`; unset uses the preset's default. */
  orientation?: "portrait" | "landscape" | (string & {});
  /** `"helvetica"`, `"times"`, or `"courier"`; unset uses the preset's default. */
  font?: "helvetica" | "times" | "courier" | (string & {});
  /** Accent colour as hex (e.g. `"#2563EB"`). */
  accent?: string;
  margin?: number;
  watermark?: string;
  /** Running header; empty string suppresses the preset's header. */
  header?: string;
  /** Running footer; empty string suppresses the preset's footer. */
  footer?: string;
  noPageNumbers?: boolean;
  author?: string;
  subject?: string;
  keywords?: string;
  /** Number of documents to compose (clamped to >= 1). */
  count?: number;
}

export interface FakePdfItem {
  base64: string;
  pages: number;
  overflowedPages: number[];
}

export interface FakePdfResult extends FakePdfItem {
  /** All composed PDFs (`length === Math.max(1, count ?? 1)`). */
  items: FakePdfItem[];
}

/**
 * Ferrimock offline/file-based & live verification services (`validate`,
 * `convert`, `consolidate`, `format`, `fakeData`, `fakeImage`, `fakePdf`,
 * `listGenerators`, `check`, `checkMcp`, `checkAi`, `checkAgainst`, etc.).
 */
export const services = {
  ...nativeServices,

  /**
   * Consolidate a mock collection file, optionally applying a declarative
   * consolidation profile (object, JSON/YAML string, or profile file path).
   */
  async consolidate(input: ConsolidateOptions): Promise<ConsolidateResult> {
    const { profile, ...rest } = input;
    const serializedProfile =
      profile !== undefined && typeof profile === "object" && profile !== null
        ? JSON.stringify(profile)
        : profile;
    return nativeServices.consolidate({
      ...rest,
      ...(serializedProfile !== undefined ? { profile: serializedProfile } : {}),
    });
  },

  /**
   * Learn an API from recordings of its traffic: an OpenAPI document, the records
   * that were seen, and a mock file that serves them and remembers what is changed.
   */
  async learn(input: LearnOptions): Promise<LearnResult> {
    return (await nativeServices.learn(input)) as LearnResult;
  },

  /** Generate one or more values from the unified fake data catalogue. */
  fakeData(input: FakeDataOptions): string[] {
    return nativeServices.fakeData(input);
  },

  /** List all available generators (including `params`, all 21 image kinds, and PDF presets). */
  listGenerators(category?: string, search?: string): GeneratorInfo[] {
    return nativeServices.listGenerators(category, search);
  },

  /** Generate one or more procedural fake images (all 21 kinds, PNG/JPEG). */
  fakeImage(input: FakeImageOptions = {}): FakeImageResult {
    return nativeServices.fakeImage(input);
  },

  /** Generate a batch of procedural fake images. */
  fakeImages(input: FakeImageOptions = {}): FakeImageItem[] {
    return nativeServices.fakeImages(input);
  },

  /** Compose one or more fake PDF documents with presets, layout, charts, tables, and headers/footers. */
  fakePdf(input: FakePdfOptions = {}): FakePdfResult {
    return nativeServices.fakePdf(input);
  },

  /** Compose a batch of fake PDF documents. */
  fakePdfs(input: FakePdfOptions = {}): FakePdfItem[] {
    return nativeServices.fakePdfs(input);
  },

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

  /**
   * Check that a running API behaves like the `machines:` of a mock file. Creates
   * its own test data, so point it at a test environment.
   */
  async checkConformance(options: CheckConformanceOptions): Promise<CheckReport> {
    const json = await checkConformance(JSON.stringify(options));
    return JSON.parse(json) as CheckReport;
  },

  /** Infer the state machine a running API implements, as YAML. */
  async learnMachine(options: LearnMachineOptions): Promise<LearnedMachine> {
    const json = await learnMachine(JSON.stringify(options));
    return JSON.parse(json) as LearnedMachine;
  },
};
