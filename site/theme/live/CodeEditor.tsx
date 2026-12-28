import { CodeView } from '../components/CodeView';
import type { CodeLanguage } from '../data/landingData';

interface CodeEditorProps {
  label: string;
  value: string;
  language: CodeLanguage;
  onChange: (value: string) => void;
  onRun: () => void;
}

/** A text field over the same text in color, line on line. */
export function CodeEditor({
  label,
  value,
  language,
  onChange,
  onRun,
}: CodeEditorProps) {
  return (
    <div className="fm-live-editor">
      <div className="fm-live-code">
        <CodeView code={value} language={language} showLineNumbers={false} />
        <textarea
          aria-label={label}
          value={value}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          wrap="off"
          onChange={(event) => onChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
              event.preventDefault();
              onRun();
            }
          }}
        />
      </div>
    </div>
  );
}
