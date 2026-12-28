/**
 * Requests as `.http` files have them: a method and a path, headers, an empty
 * line and the body, with `### name` between two.
 *
 * @returns {{title?: string, method: string, path: string, headers: Record<string, string>, body: string}[]}
 */
export function parseRequests(text) {
  const parts = [];
  for (const line of text.split('\n')) {
    if (line.startsWith('###')) {
      parts.push({ title: line.slice(3).trim() || undefined, lines: [] });
      continue;
    }
    if (parts.length === 0) parts.push({ title: undefined, lines: [] });
    parts[parts.length - 1].lines.push(line);
  }
  return parts
    .map(({ title, lines }) => {
      const start = lines.findIndex((line) => line.trim());
      if (start < 0) return undefined;
      const [method, path = '/'] = lines[start].trim().split(/\s+/);
      const rest = lines.slice(start + 1);
      const gap = rest.findIndex((line) => !line.trim());
      const head = gap < 0 ? rest : rest.slice(0, gap);
      const headers = {};
      for (const line of head) {
        const at = line.indexOf(':');
        if (at > 0)
          headers[line.slice(0, at).trim()] = line.slice(at + 1).trim();
      }
      const body =
        gap < 0
          ? ''
          : rest
              .slice(gap + 1)
              .join('\n')
              .trim();
      return { title, method: method.toUpperCase(), path, headers, body };
    })
    .filter(Boolean);
}

/** The body as it goes out: the lines of a form end as those of mail do. */
export function bodyOf(request) {
  return /^--\S+\n/.test(request.body)
    ? request.body.replace(/\r?\n/g, '\r\n')
    : request.body;
}

/** A template on its own, as the mock that answers with it. */
export function templateMock(template) {
  const lines = template.trimEnd().split('\n');
  const inside = lines.map((line) => `        ${line}`).join('\n');
  return `mocks:\n  - id: template\n    match: { url: / }\n    response:\n      template: |\n${inside}\n`;
}
