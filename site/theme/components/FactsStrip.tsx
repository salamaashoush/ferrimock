const FACTS: Array<[string, string]> = [
  ['102 ns', 'to match a request, on one core of an Apple M5 Max'],
  ['4 to 6×', 'faster than MSW 2, with the same handlers in Bun'],
  [
    '1,500',
    'requests in a complete suite for a small workflow, in 0.1 seconds',
  ],
  ['0', 'solvers, accounts or JVMs to install before the first proof'],
];

export function FactsStrip() {
  return (
    <div className="fm-container">
      <dl className="fm-facts">
        {FACTS.map(([value, meaning]) => (
          <div key={value}>
            <dt>{value}</dt>
            <dd>{meaning}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
