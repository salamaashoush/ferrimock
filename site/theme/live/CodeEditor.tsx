import { useRef } from 'react';
import { CodeView } from '../components/CodeView';
import type { CodeLanguage } from '../data/landingData';

interface CodeEditorProps {
  label: string;
  value: string;
  language: CodeLanguage;
  onChange: (value: string) => void;
  onRun: () => void;
  hasNumbers?: boolean;
  placeholder?: string;
  /** The line that an error is about. */
  wrongLine?: number;
}

/** A text field over the same text in color, line on line. */
export function CodeEditor({
  label,
  value,
  language,
  onChange,
  onRun,
  hasNumbers = false,
  placeholder,
  wrongLine,
}: CodeEditorProps) {
  // Tab indents, and after Escape it leaves the field, as it does elsewhere.
  const leaves = useRef(false);
  const lines = value.split('\n').length;
  return (
    <div className="fm-ed">
      {hasNumbers && (
        <div className="fm-ed-numbers" aria-hidden="true">
          {Array.from({ length: lines }, (_, at) => at + 1).map((line) => (
            <span key={line} data-wrong={line === wrongLine}>
              {line}
            </span>
          ))}
        </div>
      )}
      <div className="fm-ed-text">
        {wrongLine !== undefined && (
          <div
            className="fm-ed-wrong"
            style={{ '--line': wrongLine - 1 } as React.CSSProperties}
          />
        )}
        <CodeView code={value} language={language} showLineNumbers={false} />
        <textarea
          aria-label={label}
          value={value}
          placeholder={placeholder}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          autoComplete="off"
          wrap="off"
          onChange={(event) => onChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
              event.preventDefault();
              onRun();
            } else if (
              event.key === 'Tab' &&
              !event.shiftKey &&
              !leaves.current
            ) {
              event.preventDefault();
              // The one way to insert text that undo knows about.
              document.execCommand('insertText', false, '  ');
            }
            leaves.current = event.key === 'Escape';
          }}
        />
      </div>
    </div>
  );
}
