export type CodeLanguage =
  | 'yaml'
  | 'typescript'
  | 'rust'
  | 'bash'
  | 'json'
  | 'toml'
  | 'graphql';

interface Token {
  type:
    | 'plain'
    | 'comment'
    | 'string'
    | 'keyword'
    | 'type'
    | 'number'
    | 'attr'
    | 'fn'
    | 'key';
  value: string;
}

const RUST_KEYWORDS = new Set([
  'as',
  'async',
  'await',
  'const',
  'crate',
  'else',
  'enum',
  'extern',
  'false',
  'fn',
  'for',
  'if',
  'impl',
  'in',
  'let',
  'loop',
  'match',
  'mod',
  'move',
  'mut',
  'pub',
  'ref',
  'return',
  'self',
  'Self',
  'static',
  'struct',
  'super',
  'trait',
  'true',
  'type',
  'use',
  'where',
  'while',
]);

const TS_KEYWORDS = new Set([
  'as',
  'async',
  'await',
  'const',
  'else',
  'export',
  'false',
  'for',
  'from',
  'function',
  'if',
  'import',
  'in',
  'let',
  'new',
  'null',
  'of',
  'return',
  'true',
  'try',
  'type',
  'typeof',
  'undefined',
  'var',
  'void',
  'while',
]);

const BASH_KEYWORDS = new Set([
  'ferrimock',
  'ferridriver',
  'ferricheck',
  'cargo',
  'curl',
  'npm',
  'bun',
  'npx',
  'bash',
]);

const GRAPHQL_KEYWORDS = new Set([
  'query',
  'mutation',
  'subscription',
  'fragment',
  'on',
  'type',
  'input',
  'enum',
  'schema',
  'true',
  'false',
  'null',
]);

const YAML_HTTP_VERBS = new Set([
  'GET',
  'POST',
  'PUT',
  'PATCH',
  'DELETE',
  'HEAD',
  'OPTIONS',
]);

function tokenizeYamlLine(line: string): Token[] {
  const trimmed = line.trimStart();
  if (trimmed.startsWith('#')) {
    return [{ type: 'comment', value: line }];
  }

  // Match optional indent + list dash + key: rest
  const keyMatch = /^(\s*(?:-\s+)?)([A-Za-z0-9_.-]+)(:)(\s*)(.*)$/.exec(line);
  if (keyMatch) {
    const [, prefix, key, colon, space, rest] = keyMatch;
    const tokens: Token[] = [];
    if (prefix) tokens.push({ type: 'plain', value: prefix });
    tokens.push({ type: 'key', value: key });
    tokens.push({ type: 'plain', value: colon + space });
    if (rest.length > 0) {
      tokens.push(...tokenizeYamlValue(rest));
    }
    return tokens;
  }

  return tokenizeYamlValue(line);
}

function tokenizeYamlValue(val: string): Token[] {
  const tokens: Token[] = [];
  const regex =
    /(#.*$|\{\{[^}]*\}\}|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\b[A-Za-z_][A-Za-z0-9_.-]*(?=\s*:)|\b(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b|\b(?:true|false|null|auto|strict|rest|graphql|mcp|anthropic|openai_chat|gemini)\b|\b\d+(?:\.\d+)?(?:ms|s|m)?\b)/g;
  let lastIndex = 0;
  let match = regex.exec(val);
  while (match !== null) {
    if (match.index > lastIndex) {
      tokens.push({ type: 'plain', value: val.slice(lastIndex, match.index) });
    }
    const piece = match[0];
    if (piece.startsWith('#')) {
      tokens.push({ type: 'comment', value: piece });
    } else if (piece.startsWith('{{')) {
      tokens.push({ type: 'attr', value: piece });
    } else if (piece.startsWith('"') || piece.startsWith("'")) {
      tokens.push({ type: 'string', value: piece });
    } else if (val[regex.lastIndex] === ':') {
      tokens.push({ type: 'key', value: piece });
    } else if (YAML_HTTP_VERBS.has(piece)) {
      tokens.push({ type: 'type', value: piece });
    } else if (
      /^(?:true|false|null|auto|strict|rest|graphql|mcp|anthropic|openai_chat|gemini)$/.test(
        piece,
      )
    ) {
      tokens.push({ type: 'keyword', value: piece });
    } else {
      tokens.push({ type: 'number', value: piece });
    }
    lastIndex = regex.lastIndex;
    match = regex.exec(val);
  }
  if (lastIndex < val.length) {
    tokens.push({ type: 'plain', value: val.slice(lastIndex) });
  }
  return tokens.length > 0 ? tokens : [{ type: 'plain', value: '' }];
}

function tokenizeLine(line: string, language: CodeLanguage): Token[] {
  if (language === 'yaml') {
    return tokenizeYamlLine(line);
  }

  if (language === 'toml') {
    const trimmed = line.trimStart();
    if (trimmed.startsWith('#')) {
      return [{ type: 'comment', value: line }];
    }
    if (trimmed.startsWith('[')) {
      return [{ type: 'attr', value: line }];
    }
    const eqIdx = line.indexOf('=');
    if (eqIdx > 0) {
      const left = line.slice(0, eqIdx);
      const right = line.slice(eqIdx + 1);
      const tokens: Token[] = [
        { type: 'key', value: left },
        { type: 'plain', value: '=' },
      ];
      const rTrim = right.trim();
      if (rTrim.startsWith('"') || rTrim.startsWith("'")) {
        tokens.push({ type: 'string', value: right });
      } else if (/^\d+$/.test(rTrim)) {
        tokens.push({ type: 'number', value: right });
      } else if (rTrim === 'true' || rTrim === 'false') {
        tokens.push({ type: 'keyword', value: right });
      } else {
        tokens.push({ type: 'plain', value: right });
      }
      return tokens;
    }
    return [{ type: 'plain', value: line }];
  }

  if (language === 'json') {
    const tokens: Token[] = [];
    const regex =
      /("(?:[^"\\]|\\.)*")(\s*:)?|\b(true|false|null)\b|\b-?\d+(?:\.\d+)?\b/g;
    let lastIndex = 0;
    let match = regex.exec(line);
    while (match !== null) {
      if (match.index > lastIndex) {
        tokens.push({
          type: 'plain',
          value: line.slice(lastIndex, match.index),
        });
      }
      if (match[1] && match[2]) {
        tokens.push({ type: 'key', value: match[1] });
        tokens.push({ type: 'plain', value: match[2] });
      } else if (match[1]) {
        tokens.push({ type: 'string', value: match[1] });
      } else if (match[3]) {
        tokens.push({ type: 'keyword', value: match[3] });
      } else {
        tokens.push({ type: 'number', value: match[0] });
      }
      lastIndex = regex.lastIndex;
      match = regex.exec(line);
    }
    if (lastIndex < line.length) {
      tokens.push({ type: 'plain', value: line.slice(lastIndex) });
    }
    return tokens.length > 0 ? tokens : [{ type: 'plain', value: '' }];
  }

  if (language === 'graphql') {
    const trimmed = line.trimStart();
    if (trimmed.startsWith('#')) {
      return [{ type: 'comment', value: line }];
    }
    const tokens: Token[] = [];
    const regex =
      /("[^"]*"|\$[a-zA-Z_][a-zA-Z0-9_]*|\b[A-Z][A-Za-z0-9_]*\b|\b[a-z_][a-zA-Z0-9_]*\b|\b\d+\b)/g;
    let lastIndex = 0;
    let match = regex.exec(line);
    while (match !== null) {
      if (match.index > lastIndex) {
        tokens.push({
          type: 'plain',
          value: line.slice(lastIndex, match.index),
        });
      }
      const val = match[0];
      if (val.startsWith('"')) {
        tokens.push({ type: 'string', value: val });
      } else if (val.startsWith('$')) {
        tokens.push({ type: 'attr', value: val });
      } else if (GRAPHQL_KEYWORDS.has(val)) {
        tokens.push({ type: 'keyword', value: val });
      } else if (/^[A-Z]/.test(val)) {
        tokens.push({ type: 'type', value: val });
      } else if (/^\d/.test(val)) {
        tokens.push({ type: 'number', value: val });
      } else {
        tokens.push({ type: 'plain', value: val });
      }
      lastIndex = regex.lastIndex;
      match = regex.exec(line);
    }
    if (lastIndex < line.length) {
      tokens.push({ type: 'plain', value: line.slice(lastIndex) });
    }
    return tokens.length > 0 ? tokens : [{ type: 'plain', value: '' }];
  }

  if (language === 'bash') {
    const trimmed = line.trimStart();
    if (trimmed.startsWith('#')) {
      return [{ type: 'comment', value: line }];
    }
    const tokens: Token[] = [];
    const regex =
      /("[^"]*"|'[^']*'|--?[a-zA-Z0-9-]+|\$[A-Z0-9_]+|\b(?:V\d{3}|MCP-\d{2}|AI-\d{2})\b|\b(?:FAIL|PASS|ERROR|WARN|UNSAT|WITNESS|PROVED|VIOLATED|VIOLATION)\b|\b[A-Z][A-Z0-9_]+(?==)|\b[a-z][a-zA-Z0-9_-]*\b)/g;
    let lastIndex = 0;
    let match = regex.exec(line);
    while (match !== null) {
      if (match.index > lastIndex) {
        tokens.push({
          type: 'plain',
          value: line.slice(lastIndex, match.index),
        });
      }
      const val = match[0];
      if (val.startsWith('"') || val.startsWith("'")) {
        tokens.push({ type: 'string', value: val });
      } else if (val.startsWith('-')) {
        tokens.push({ type: 'attr', value: val });
      } else if (/^(?:V\d{3}|MCP-\d{2}|AI-\d{2})$/.test(val)) {
        tokens.push({ type: 'keyword', value: val });
      } else if (
        val.startsWith('$') ||
        /^(?:FAIL|PASS|ERROR|WARN|UNSAT|WITNESS|PROVED|VIOLATED|VIOLATION)$/.test(
          val,
        ) ||
        /^[A-Z][A-Z0-9_]+$/.test(val)
      ) {
        tokens.push({ type: 'type', value: val });
      } else if (BASH_KEYWORDS.has(val)) {
        tokens.push({ type: 'keyword', value: val });
      } else {
        tokens.push({ type: 'plain', value: val });
      }
      lastIndex = regex.lastIndex;
      match = regex.exec(line);
    }
    if (lastIndex < line.length) {
      tokens.push({ type: 'plain', value: line.slice(lastIndex) });
    }
    return tokens.length > 0 ? tokens : [{ type: 'plain', value: '' }];
  }

  // Rust & TypeScript tokenizer
  const kwSet = language === 'rust' ? RUST_KEYWORDS : TS_KEYWORDS;
  const tokens: Token[] = [];
  const regex =
    /(\/\/.*$|#\[[^\]]*\]|"[^"]*"|'[^']*'|`[^`]*`|\b\d+(?:\.\d+)?\b|\b[A-Z][A-Za-z0-9_]*\b|\b[a-z_][a-zA-Z0-9_]*!?(?=\s*\()|\b[a-z_][a-zA-Z0-9_]*\b)/g;
  let lastIndex = 0;
  let match = regex.exec(line);
  while (match !== null) {
    if (match.index > lastIndex) {
      tokens.push({
        type: 'plain',
        value: line.slice(lastIndex, match.index),
      });
    }
    const val = match[0];
    if (val.startsWith('//')) {
      tokens.push({ type: 'comment', value: val });
    } else if (val.startsWith('#[')) {
      tokens.push({ type: 'attr', value: val });
    } else if (
      val.startsWith('"') ||
      val.startsWith("'") ||
      val.startsWith('`')
    ) {
      tokens.push({ type: 'string', value: val });
    } else if (/^\d/.test(val)) {
      tokens.push({ type: 'number', value: val });
    } else if (kwSet.has(val)) {
      tokens.push({ type: 'keyword', value: val });
    } else if (/^[A-Z]/.test(val)) {
      tokens.push({ type: 'type', value: val });
    } else if (val.endsWith('!') || line[regex.lastIndex] === '(') {
      tokens.push({ type: 'fn', value: val });
    } else {
      tokens.push({ type: 'plain', value: val });
    }
    lastIndex = regex.lastIndex;
    match = regex.exec(line);
  }
  if (lastIndex < line.length) {
    tokens.push({ type: 'plain', value: line.slice(lastIndex) });
  }
  return tokens.length > 0 ? tokens : [{ type: 'plain', value: '' }];
}

interface CodeLineEntry {
  number: number;
  tokens: Array<Token & { offset: number }>;
}

function buildLines(code: string, language: CodeLanguage): CodeLineEntry[] {
  const rawLines = code.split('\n');
  const result: CodeLineEntry[] = [];
  for (let i = 0; i < rawLines.length; i++) {
    const rawTokens = tokenizeLine(rawLines[i], language);
    let offset = 0;
    const tokens = rawTokens.map((tok) => {
      const entry = { ...tok, offset };
      offset += tok.value.length || 1;
      return entry;
    });
    result.push({ number: i + 1, tokens });
  }
  return result;
}

interface CodeViewProps {
  code: string;
  language: CodeLanguage;
  showLineNumbers?: boolean;
  highlightLines?: number[];
}

export function CodeView({
  code,
  language,
  showLineNumbers = true,
  highlightLines,
}: CodeViewProps) {
  const lines = buildLines(code, language);
  const highlighted =
    highlightLines && highlightLines.length > 0
      ? new Set(highlightLines)
      : null;

  return (
    <pre className="fm-codeview" data-lang={language}>
      <code>
        {lines.map((line) => {
          const isHighlighted = highlighted?.has(line.number) ?? false;
          return (
            <span
              key={line.number}
              className={`fm-code-line${isHighlighted ? ' is-highlighted' : ''}`}
              style={
                isHighlighted
                  ? {
                      background:
                        'linear-gradient(90deg, rgba(16, 185, 129, 0.14) 0%, rgba(6, 182, 212, 0.05) 100%)',
                      boxShadow: 'inset 2px 0 0 var(--fm-accent, #10b981)',
                      margin: '0 -18px',
                      padding: '0 18px',
                    }
                  : undefined
              }
            >
              {showLineNumbers && (
                <span className="fm-code-ln" aria-hidden="true">
                  {line.number}
                </span>
              )}
              <span className="fm-code-content">
                {line.tokens.map((tok) =>
                  tok.type === 'plain' ? (
                    <span key={tok.offset}>{tok.value}</span>
                  ) : (
                    <span key={tok.offset} className={`fm-tok-${tok.type}`}>
                      {tok.value}
                    </span>
                  ),
                )}
              </span>
            </span>
          );
        })}
      </code>
    </pre>
  );
}
