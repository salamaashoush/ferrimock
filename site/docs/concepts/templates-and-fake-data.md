# Templates & Procedural Fake Media

`ferrimock` compiles response templates through a **3-tier engine** so simple interpolations run in hundreds of nanoseconds while full Tera logic, 150+ fake data generators, and procedural PNG/JPEG/PDF synthesis remain available whenever you need them.

## 3-Tier Compiled Template Engine

On first use, every `response.template` is analyzed and cached per thread by template hash into one of three tiers:

| Tier | Trigger | Execution Path | Measured Latency (`try_match_sync`) |
|---|---|---|---:|
| **Tier 1: Literal** | No `{{`, `{%`, or `{#` syntax | Zero-copy `Bytes` emit | **101.9 ns** (`9.8M/s`) |
| **Tier 2: Fast Template** | Simple `{{ ... }}` of `captures.*`, `query.*`, `headers.*`, `vars.*`, `method`, `path`, `uri`, `now()`, and built-in `fake_*()` with literal args | Flat `Arc<[TemplateSegment]>` bytecode evaluated directly against borrowed HTTP parts (skips `RequestContext` and Tera VM completely) | **329.1 ns** (`3.0M/s`) |
| **Tier 3: Full Tera** | Control flow (`{% if %}`, `{% for %}`), filters (`\|`), expressions, `body`/`body_json`, `store_*`, `machine_*`, `entity_*`, or custom plugins | Cached Tera template runtime | **669.9 ns** (`1.5M/s`) |

```yaml
- id: fast-tier-2-user
  match: "GET /api/users/:id"
  response:
    status: 200
    headers:
      content-type: application/json
    template: |
      {
        "id": "{{ captures.id }}",
        "name": "{{ fake_name() }}",
        "email": "{{ fake_email() }}",
        "createdAt": "{{ now() }}"
      }
```

## Deterministic Seeded `fake.*` (150+ Generators)

All scalar, text, network, finance, auth, place, and media generators share a single reproducible seed:

- **CLI:** `ferrimock --seed 42 mock serve ./mocks` (or `FERRIMOCK_SEED=42`)
- **Node/Bun:** `fake.setSeed(42)` and `fake.resetSeedStreams()` in `beforeEach`
- **Per-mock isolation:** Templates receive a dedicated deterministic stream keyed by mock `id`, so interleaving requests across different endpoints never perturbs another mock's generated values.

Common template functions and JS `fake.*` equivalents:

| Category | Examples (Tera / JS) |
|---|---|
| Identity | `fake_uuid()` / `fake.uuid()`, `fake_name()` / `fake.name()`, `fake_email()` / `fake.email()`, `fake_phone()` / `fake.phone()` |
| Internet & Auth | `fake_url()`, `fake_ipv4()`, `fake_jwt()`, `fake_user_agent()` |
| Location & Org | `fake_city()`, `fake_country()`, `fake_company()`, `fake_address()` |
| Text & Commerce | `fake_sentence()`, `fake_paragraph()`, `fake_credit_card()`, `fake_price()` |

Run `ferrimock fake list` to browse every built-in generator by category.

## Procedural Images & Multi-Page PDFs (`fake-media`)

Enabled by default via the `fake-media` Cargo feature (omit with `--no-default-features --features engine` for a lean 176-crate embedder). Generates realistic PNG/JPEG images and multi-page PDF documents completely in-process with zero disk fixtures and zero network access.

### All 21 Procedural Image Kinds

| Image Kind | Description |
|---|---|
| `placeholder` | Size label on a flat panel |
| `avatar` | Initials on a colored disc |
| `gradient` | Two-stop linear gradient (`horizontal`, `vertical`, `diagonal`) |
| `mesh` | Four-corner gradient mesh |
| `checkerboard` | Alternating squares |
| `noise` | Per-pixel noise (grayscale or `--colored`) |
| `stripes` | Banded stripes |
| `text` | Centered text on a panel |
| `solid` | Single flat color |
| `plasma` | Smooth multi-frequency color field (`--octaves`) |
| `photo` | Procedural landscape (sky, sun, layered hills) |
| `scan` | Scanned document page (ruled text, speckle, vignette) |
| `chart` | Bar, line, or area chart (`--kind`, `--points`) |
| `qr` | QR-shaped module matrix with finder patterns |
| `barcode` | Code 128-shaped bars and digits |
| `identicon` | Symmetric block avatar derived from `--id-seed` |
| `screenshot` | App window chrome, sidebar, and dashboard cards (`--dark`) |
| `heatmap` | Cell grid over a blue-to-red ramp (`--cells`, `--rows`) |
| `waveform` | Mirrored audio waveform envelope |
| `map` | Abstract streets, city blocks, and a river |
| `blueprint` | Technical schematic drawing on grid paper |

### All 20 Stock PDF Document Presets

Text is measured against page dimensions with Adobe base-14 font metrics, flowing cleanly across pages and repeating table headers across page breaks:

`invoice`, `statement`, `payslip`, `receipt`, `purchase-order`, `packing-slip`, `contract`, `nda`, `letter`, `memo`, `report`, `manual`, `newsletter`, `resume`, `form`, `timesheet`, `lab-report`, `certificate`, `slides`, `plain`.

Customize with `--page-size` (`a4`, `a3`, `a5`, `letter`, `legal`, `tabloid`), `--orientation`, `--font`, `--accent`, `--watermark`, `--table ROWSxCOLS`, `--chart KIND:POINTS`, `--image WxH`, `--paragraphs`, `--list`, `--kv`, `--callouts`, and `--columns`.

### Usage Across CLI, Templates & JS

```bash
ferrimock --seed 42 fake pdf --preset invoice --pages 2 --watermark COPY -o invoice.pdf
ferrimock fake image screenshot --dark -W 1440 -H 900 -o app.png
ferrimock fake image identicon --id-seed ada -s 256 -o avatar.png
```

```jinja
{{ fake_document(preset="invoice", pages=2, watermark="COPY") }}
{{ fake_document_data_uri(preset="receipt", font="courier") }}
{{ fake_image_photo(width=1200, height=420) }}
{{ fake_image_chart(kind="line", points=12) }}
{{ fake_image_identicon(seed=captures.id, size=128) }}
```

```ts
import { fake } from "ferrimock";

const pdfBase64 = fake.document({ preset: "lab-report", pageSize: "letter" });
const imgBase64 = fake.imageScreenshot({ width: 1440, height: 900, dark: true });
```
