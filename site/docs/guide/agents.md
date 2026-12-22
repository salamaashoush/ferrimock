# Coding Agents

An agent that writes a backend also writes its tests, so both share the same misunderstandings. ferrimock gives it something to check against that it did not make up. Two skills teach agents how:

| Skill | What the agent does |
|---|---|
| `prove-backend` | Writes the workflow down from your requirements, runs [`ferrimock check conform`](/verify/conformance) against the server it wrote, and fixes what it finds until the whole suite passes |
| `mock-api` | Stands up a mock of an API that is not built, not reachable or has to fail on demand, and checks it |

They use the `ferrimock` command and need no server of their own. Install both into a project with the [`skills`](https://github.com/vercel-labs/skills) command, which knows Claude Code, Cursor, Codex and others:

```bash
npx skills add salamaashoush/ferrimock
npm install -g @ferrimock/cli
```

Or copy the folders of [`skills/`](https://github.com/salamaashoush/ferrimock/tree/main/skills) to where your agent looks for them, such as `.claude/skills/`.

## What you get out of it

Ask for a backend the way you would anyway, for example "add cancellation to the booking API". The agent ends with a file such as `booking.conform.yaml` and a line like this:

```text
[info V105 conformance-complete] booking: all 105 tests of a complete suite passed (1931 requests
on 266 instances). If the server answers the same requests the same way and has at most 6 states per
instance (5 in the model, 1 hidden), it behaves exactly like machine `booking` for these requests
```

Read the `machines:` part of the file. It is short, and it is what the agent understood of your requirements. If it says what you meant, so does the server, within the bound the line gives. Keep the file and [run it in CI](/verify/overview#in-ci).
