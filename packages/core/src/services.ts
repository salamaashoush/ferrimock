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
  /** `"ts"` for `records.ts` and `handlers.ts`, or `"yaml"` for a mock file. */
  as?: "ts" | "yaml";
  /** Write over what you changed. Without it a change stays, beside what is new. */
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

/** Where the state of a record may lead, as the traffic showed. */
export interface LearnedStates {
  /** `Order.status` */
  field: string;
  states: Record<string, Record<string, string>>;
  /** Events that were refused, as `"pay in paid"`. */
  refused: string[];
  /** Events that nobody has tried, and that are refused as well. */
  guessed: string[];
}

export interface LearnResult {
  report: {
    apis: {
      name: string;
      origin?: string;
      entities: LearnedEntity[];
      operations: LearnedOperation[];
      machines: LearnedStates[];
    }[];
    /** Requests that were read. */
    requests: number;
    /** Requests that are part of a page and not of an API. */
    assets: number;
  };
  files: { name: string; content: Buffer }[];
  /** Where the files are, when they were written. */
  written: string[];
  /** Places that stayed as you made them, though something else was learned. */
  kept: { file: string; line: number; learned: string }[];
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
  | "person"
  | "photo"
  | "product"
  | "food"
  | "logo"
  | "icon"
  | "banner"
  | "cover"
  | "chart"
  | "screenshot"
  | "code"
  | "terminal"
  | "diagram"
  | "map"
  | "floorplan"
  | "blueprint"
  | "heatmap"
  | "card"
  | "badge"
  | "signature"
  | "waveform"
  | "pattern"
  | "empty"
  | "document"
  | "scan"
  | "placeholder"
  | "avatar"
  | "identicon"
  | "qr"
  | "barcode"
  | "gradient"
  | "mesh"
  | "plasma"
  | "noise"
  | "checkerboard"
  | "stripes"
  | "text"
  | "solid"
  | (string & {});

export type FakeImageFormat =
  | "png"
  | "jpeg"
  | "jpg"
  | "webp"
  | "gif"
  | "bmp"
  | "ico"
  | "svg"
  | (string & {});

export interface FakeImageOptions {
  /** Image kind (defaults to `"placeholder"`). */
  kind?: FakeImageKind;
  width?: number;
  height?: number;
  bgColor?: string;
  textColor?: string;
  text?: string;
  initials?: string;
  startColor?: string;
  endColor?: string;
  direction?: string;
  /** Output format (defaults to `"png"`). */
  format?: FakeImageFormat;
  quality?: number;
  colored?: boolean;
  /** Detail octaves for `plasma`. */
  octaves?: number;
  /** Grid or module count for `qr`, `heatmap`, `identicon`, `scan`. */
  cells?: number;
  /** Row count for `heatmap`. */
  rows?: number;
  /** Which one of its kind: `sea` of a photo, `login` of a screenshot, `donut` of a chart. */
  style?: string;
  /** Heading of a chart, a screen or a card. */
  title?: string;
  /** Numbers of a chart (`[3, 5]`, `{ May: 3 }`), or what a document is about. */
  data?: unknown;
  /** Data points for `chart`, digits for `barcode`. */
  points?: number;
  /** Seed string for `identicon`. */
  seed?: string;
  /** Dark `screenshot`, `chart`, `map` or `logo`. */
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
  | "record"
  | "quote"
  | "credit-note"
  | "menu"
  | "minutes"
  | "prescription"
  | "policy"
  | "paper"
  | "book"
  | "itinerary"
  | "ticket"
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
  /** What it is about, such as the order that an API answered with. */
  data?: unknown;
  /** Whose names, money and dates it has, such as `"de-DE"`. */
  locale?: string;
  /** Pictures of the pages instead of text, as a scanner makes them. */
  scanned?: boolean;
  /** What a reader has to know to open it. */
  password?: string;
  /** Number of documents to compose (clamped to >= 1). */
  count?: number;
}

export interface FakePdfItem {
  base64: string;
  pages: number;
  overflowedPages: number[];
}

export interface FakeFileOptions {
  /**
   * Its name, which says the format and mostly also what it is: `invoice.docx`,
   * `orders.xlsx`, `backup.zip`.
   */
  name: string;
  /**
   * What it is about where the name does not say: a preset of a PDF, the subject of a table,
   * the kind of an image, `melody` or `noise`.
   */
  about?: string;
  title?: string;
  /** The words of a document. */
  text?: string;
  /** What it is made of: an order for an invoice, records for a table, events for a calendar. */
  data?: unknown;
  /** Whose names, money and dates it has, such as `"de-DE"`. */
  locale?: string;
  /** Rows, events, contacts, points or lines. */
  rows?: number;
  /** How long a recording is. */
  seconds?: number;
  width?: number;
  height?: number;
  /** The names of the files in an archive, or that a message brings. */
  files?: string[];
  /** The exact size. The file still opens. */
  bytes?: number;
  /** What is wrong with it. */
  fault?: "truncated" | "corrupt" | "empty";
}

export interface FakeFile {
  name: string;
  mimeType: string;
  bytes: Buffer;
}

export interface FakePdfResult extends FakePdfItem {
  /** All composed PDFs (`length === Math.max(1, count ?? 1)`). */
  items: FakePdfItem[];
}

/**
 * Ferrimock offline/file-based & live verification services (`validate`,
 * `convert`, `consolidate`, `format`, `fakeData`, `fakeFile`, `fakeImage`, `fakePdf`,
 * `listGenerators`, `check`, `checkMcp`, `checkAi`, `checkAgainst`, etc.).
 */
export const services = {
  ...nativeServices,

  /**
   * Consolidate a mock collection file, optionally applying a declarative
   * consolidation profile (object, JSON/YAML string, or profile file path).
   */
  async consolidate(input: ConsolidateOptions): Promise<ConsolidateResult> {
    return nativeServices.consolidate(input);
  },

  /**
   * Learn an API from recordings of its traffic: its records, how they belong
   * together, and what serves them and remembers what a client changes.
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

  /** Make a file of any format, by its name: `invoice.docx`, `orders.xlsx`, `clip.mp4`. */
  fakeFile(input: FakeFileOptions): FakeFile {
    return nativeServices.fakeFile(input);
  },

  /** Generate one or more fake images. */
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
