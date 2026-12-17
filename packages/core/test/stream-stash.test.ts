import { describe, it, expect } from "bun:test";
import { stashResponse, takeResponse } from "../src/stream-stash.js";

describe("stream-stash", () => {
  it("preserves entries stashed when map.size <= 64 across the 256-entry prune boundary", () => {
    // Stash an early entry while map.size <= 64 (hot path sets at: 0).
    const earlyRes = new Response("early-live-body", { status: 201 });
    const earlyToken = stashResponse(earlyRes);

    // Advance the sequence counter well past multiple 256-entry prune boundaries
    // while keeping map.size small (stash + immediately take each intermediate).
    for (let i = 0; i < 600; i++) {
      const tmp = new Response(`tmp-${i}`);
      const tok = stashResponse(tmp);
      const taken = takeResponse(tok);
      expect(taken).toBe(tmp);
    }

    // The early entry must NOT have been prematurely pruned when seq hit 256 / 512.
    const retrieved = takeResponse(earlyToken);
    expect(retrieved).toBe(earlyRes);
    expect(retrieved?.status).toBe(201);

    // Second take returns undefined (one-shot consumption).
    expect(takeResponse(earlyToken)).toBeUndefined();
  });

  it("preserves multiple concurrent entries across the 256-entry prune boundary", () => {
    const tokens: Array<{ token: string; res: Response }> = [];
    for (let i = 0; i < 300; i++) {
      const res = new Response(`concurrent-${i}`);
      tokens.push({ token: stashResponse(res), res });
    }

    for (const { token, res } of tokens) {
      expect(takeResponse(token)).toBe(res);
    }
  });

  it("prunes genuinely expired entries after STASH_TTL_MS on a subsequent prune tick", () => {
    const originalNow = Date.now;
    let fakeNow = 1_700_000_000_000;
    Date.now = () => fakeNow;

    try {
      const staleRes = new Response("abandoned");
      const staleToken = stashResponse(staleRes);

      // Advance across one 256 boundary so the hot-path entry (at: 0) gets stamped with fakeNow.
      for (let i = 0; i < 256; i++) {
        const tok = stashResponse(new Response("ok"));
        takeResponse(tok);
      }
      // Still within TTL, so it must still be alive right after the first prune tick.
      // Advance clock past STASH_TTL_MS (60_000ms) and trigger another prune tick.
      fakeNow += 65_000;
      for (let i = 0; i < 256; i++) {
        const tok = stashResponse(new Response("ok2"));
        takeResponse(tok);
      }

      // Now the abandoned entry must have been pruned.
      expect(takeResponse(staleToken)).toBeUndefined();
    } finally {
      Date.now = originalNow;
    }
  });
});
