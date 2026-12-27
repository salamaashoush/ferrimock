# Templates & Procedural Fake Media

`ferrimock` compiles response templates through a **3-tier engine** so simple interpolations run in hundreds of nanoseconds while full Tera control flow, 150+ seeded fake generators, and procedural PNG/JPEG/PDF synthesis remain available whenever you need them.

## 3-Tier Compiled Template Engine

On first use, every `response.template` is analyzed and cached per thread by template hash into one of three tiers:

| Tier | Trigger | Execution Path | Measured Latency (`try_match_sync`) |
|---|---|---|---:|
| **Tier 1: Literal** | No `{{`, `{%`, or `{#` syntax | Zero-copy `Bytes` emit | **101.9 ns** (`9.8M/s`) |
| **Tier 2: Fast Template** | Simple `{{ ... }}` of `captures.*`, `query.*`, `headers.*`, `vars.*`, `method`, `path`, `uri`, `now()`, and built-in `fake_*()` with literal args | Flat `Arc<[TemplateSegment]>` bytecode evaluated directly against borrowed HTTP parts (skips `RequestContext` and Tera VM completely) | **329.1 ns** (`3.0M/s`) |
| **Tier 3: Full Tera** | Control flow (`{% if %}`, `{% for %}`), filters (`\|`), expressions, `body` / `body_json`, `store_*`, `machine_*`, `entity_*`, `graphql_*`, or custom plugins | Cached Tera template runtime | **669.9 ns** (`1.5M/s`) |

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

:::tip
The quotes around `{{ captures.id }}` are fast and fragile: an id with a `"` in it breaks the JSON, which `ferrimock check` reports as `V012`. Where that can happen, write `{{ captures.id | json_encode }}` without quotes, `{{ captures.id | json_value }}` for a number (`42` stays one, anything else is a string), or restrict the route: `~^/api/users/(?P<id>[0-9]+)$`.
:::

## Template Variables, Built-ins & Filters

### Request & Context Variables

| Variable | Available In | Description |
|---|---|---|
| `captures` | All templates | Named path captures (`:id`, `{id}`, regex named groups), decoded |
| `query` | All templates | Query parameters (`{{ query.page }}`), decoded, with `+` as a space |
| `headers` | All templates | Lowercased request headers (`{{ headers["x-tenant"] }}`) |
| `method`, `path`, `uri` | All templates | HTTP method, request path, and full request URI |
| `body`, `body_json` | Tier 3 Tera & guards | Raw UTF-8 request body string and parsed JSON tree |
| `vars` | All templates | Merged variables (`global < collection < mock`) |
| `args` | Tier 3 Tera | Shortcut for `vars.args` when supplied |
| `mcp.*` | `response.mcp` | `mcp.arguments`, `mcp.params`, `mcp.uri_params`, `mcp.uri`, `mcp.tool` |
| `response.*` | `patch:` templates | Upstream `response.status`, `response.headers`, `response.body_json` |

### Built-in Functions & Custom Filters

- **Time, IDs, Random & Env:** `now(utc=true, timestamp=false, timestamp_nanos=false)`, `uuid()`, `get_random(start=1, end=100, seed=...)`, `get_env(name="API_HOST", default="localhost")`.
- **Custom Filters (in addition to Tera built-ins):** `json_encode(pretty=false)`, `json_value`, `json_decode`, `date(format="%Y-%m-%d", timezone="UTC")`, `base64_encode`, `base64_decode`, `base64_encode_urlsafe`, `base64_decode_urlsafe`, `urldecode`, `random_choice(weights=[9, 1])`, `or_null(chance=0.1)`.
- **Stateful Helpers:**
  - Key-value persistence: `store_get`, `store_set`, `store_set_nx`, `store_get_or_set`, `store_incr`, `store_decr`, `store_has`, `store_del`, `store_keys`, `store_ttl`, `store_clear`.
  - Entity World: `entity_types`, `entity_count`, `entity_get`, `entity_list`, `entity_related`, `entity_create`, `entity_update`, `entity_delete`.
  - State machines: `machine_state`, `machine_can`, `machine_fire`, `machine_try_fire`, `machine_reset`.
  - GraphQL: `graphql_error`, `graphql_field_error`, `graphql_type`, `graphql_schema`.

## Deterministic Seeded `fake.*` Catalogue (150+ Generators)

All scalar, text, network, finance, auth, place, and media generators share a single reproducible seed:

- **CLI:** `ferrimock --seed 42 serve ./mocks` (or `FERRIMOCK_SEED=42`)
- **Node/Bun:** `fake.setSeed(42)` and `fake.resetSeedStreams()` in `beforeEach`
- **Per-mock isolation:** Each mock template receives its own deterministic RNG stream keyed by mock `id`, so interleaving requests across different endpoints never perturbs another mock's generated values.

| Category | Tera Functions (`fake_*`) / JS (`fake.*`) |
|---|---|
| **Identity** | `fake_name()` / `fake.name()`, `fake_first_name()`, `fake_last_name()`, `fake_username()`, `fake_password()`, `fake_title()`, `fake_suffix()` |
| **Records** | `fake_person()`, `fake_address()`, `fake_order(items=3)`, `fake_product()`, `fake_transaction()` |
| **Contact** | `fake_email()` / `fake.email()`, `fake_free_email()`, `fake_phone()`, `fake_cell_phone()` |
| **Company** | `fake_company()`, `fake_company_suffix()`, `fake_job_title()`, `fake_industry()`, `fake_job_position()`, `fake_job_seniority()` |
| **Internet & Web** | `fake_url()`, `fake_domain()`, `fake_ipv4()`, `fake_ipv6()`, `fake_mac_address()`, `fake_user_agent()`, `fake_hex_color()`, `fake_rgb_color()`, `fake_api_url()`, `fake_webhook_url()`, `fake_pagination_url()` |
| **Finance** | `fake_credit_card()`, `fake_currency_code()`, `fake_currency_name()`, `fake_currency_symbol()`, `fake_amount()`, `fake_price(min=10, max=500)`, `fake_iban(country="DE")`, `fake_bic()`, `fake_card_expiry()`, `fake_cvv()` |
| **Identifiers & Auth** | `uuid()` / `fake_uuid()`, `fake_token()`, `fake_etag()`, `fake_numeric_id()`, `fake_short_hash()`, `fake_sha256()`, `fake_md5()`, `fake_jwt()`, `fake_isbn13()`, `fake_ulid()`, `fake_uuid_v7()`, `fake_nanoid()`, `fake_ean13()`, `fake_sku()` |
| **Date & Time** | `fake_date()`, `fake_time()`, `fake_iso_date()`, `fake_unix_timestamp()`, `fake_relative_time()`, `fake_timezone()`, `fake_birthdate(min_age=18, max_age=80)`, `fake_date_between(start="2026-01-01", end="2026-03-31")` |
| **Location** | `fake_street()`, `fake_street_address()`, `fake_city()`, `fake_state()`, `fake_state_abbr()`, `fake_zip()`, `fake_country()`, `fake_country_code()`, `fake_latitude()`, `fake_longitude()` |
| **Text & Files** | `fake_word()`, `fake_words(count=5)`, `fake_sentence()`, `fake_paragraph()`, `fake_slug()`, `fake_alphanumeric(length=12)`, `fake_filename()`, `fake_mime_type()`, `fake_semver()`, `fake_file_size()` |
| **Formats** | `fake_pattern(pattern="[A-Z]{3}-\d{4}")`, `fake_csv(columns="id,name,price", rows=10)`, `fake_xml(...)`, `fake_html(paragraphs=2)`, `fake_markdown()` |

### Values That Belong Together

Generators called one by one are of different people. A record is of one:

```jinja
{% set person = fake_person() %}{% set address = fake_address(locale="de-DE") %}
{
  "name": {{ person.name | json_encode }},
  "email": {{ person.email | json_encode }},
  "city": {{ address.city | json_encode }},
  "zip": {{ address.zip | json_encode }}
}
```

`fake_person()` has `id`, `name`, `first_name`, `last_name`, `email`, `username`, `phone` and `birthdate`; `fake_address()` has `street`, `city`, `state`, `state_code`, `zip`, `country` and `country_code`. The lines, tax and shipping of `fake_order()` make its `total`.

`locale` is one of `en-US`, `en-GB`, `fr-FR`, `de-DE`, `es-ES`, `ja-JP`, `pt-BR` and `nl-NL`, and may be shortened to `de` or `DE`. Names, addresses, telephone numbers, currencies and time zones take it.

### Lists, Odds and Nulls

```jinja
{{ fake_array(type="email", count=20, unique=true) | json_encode }}
{{ ["paid", "failed"] | random_choice(weights=[9, 1]) | json_encode }}
{{ fake_city() | or_null(chance=0.1) | json_encode }}
```

On the command line, `--with` gives what has no option of its own: `ferrimock fake data person --with locale=fr`. In Node, `fake.generate("person", { locale: "fr" })` calls any generator by its name.

Run `ferrimock fake list` (or `services.listGenerators()` in JS) to browse every generator, category, example, and option.

## Procedural Images & Multi-Page PDFs (`fake-media`)

Enabled by default via the `fake-media` Cargo feature (omit with `--no-default-features --features engine` for a lean build). Generates realistic PNG/JPEG images and multi-page PDF documents completely in-process with zero disk fixtures and zero network access.

### All 21 Procedural Image Kinds

| Image Kind | Tera Function | Description & Key Options |
|---|---|---|
| `placeholder` | `fake_placeholder(width, height, text, bg_color, text_color)` | Size label on a flat panel |
| `avatar` | `fake_avatar(initials, size, bg_color, text_color)` | Initials on a colored disc |
| `gradient` | `fake_image_gradient(width, height, start_color, end_color, direction)` | Two-stop linear gradient (`horizontal`, `vertical`, `diagonal`) |
| `mesh` | `fake_image_mesh(width, height)` | Four-corner gradient mesh |
| `checkerboard` | `fake_image_checkerboard(width, height, color1, color2, square_size)` | Alternating squares |
| `noise` | `fake_image_noise(width, height, colored)` | Per-pixel noise (grayscale or `colored=true`) |
| `stripes` | `fake_image_stripes(width, height, color1, color2, stripe_width, direction)` | Banded stripes |
| `text` | `fake_image_with_text(text, width, height, bg_color, text_color, font_size)` | Centered text on a panel |
| `solid` | `fake_png(width, height, color)` | Single flat color (also `fake_png_data_uri`, `fake_jpeg_data_uri`) |
| `plasma` | `fake_image_plasma(width, height, octaves, color)` | Smooth multi-frequency color field (`--octaves`) |
| `photo` | `fake_image_photo(width, height)` | Procedural landscape (sky, sun, layered hills) |
| `scan` | `fake_image_scan(width, height, lines)` | Scanned document page (ruled text, speckle, vignette) |
| `chart` | `fake_image_chart(width, height, kind, points, color)` | Bar, line, or area chart (`--kind`, `--points`) |
| `qr` | `fake_image_qr(size, modules, text)` | QR code that scans, of `text` or an example URL (`--text`) |
| `barcode` | `fake_image_barcode(width, height, digits, text)` | Code 128 label that scans, of `text` or a random number (`--text`) |
| `identicon` | `fake_image_identicon(seed, size, cells)` | Symmetric block avatar derived from `--for` |
| `screenshot` | `fake_image_screenshot(width, height, dark)` | App window chrome, sidebar, and dashboard cards (`--dark`) |
| `heatmap` | `fake_image_heatmap(width, height, columns, rows)` | Cell grid over a blue-to-red ramp (`--cells`, `--rows`) |
| `waveform` | `fake_image_waveform(width, height, color)` | Mirrored audio waveform envelope |
| `map` | `fake_image_map(width, height)` | Abstract streets, city blocks, and a river |
| `blueprint` | `fake_image_blueprint(width, height)` | Technical schematic drawing on grid paper |

**Output & Format Options (`FakeImageRequest` / `ferrimock fake image`):** supports `png` (default) and `jpeg` / `jpg` (`-F jpeg -q 1..100`), `--base64`, `--data-uri`, and batch generation (`-n COUNT` / `count`).

### All 20 Stock PDF Document Presets

Text is measured against page dimensions with Adobe base-14 font metrics, flowing cleanly across pages and repeating table headers across page breaks:

`invoice`, `statement`, `payslip`, `receipt`, `purchase-order`, `packing-slip`, `contract`, `nda`, `letter`, `memo`, `report`, `manual`, `newsletter`, `resume`, `form`, `timesheet`, `lab-report`, `certificate`, `slides`, `plain`.

#### Rich PDF Composition Options (`FakePdfRequest` / `ferrimock fake pdf`)

| Category | CLI Flags | JS / Rust Fields | Description |
|---|---|---|---|
| **Preset & Length** | `[KIND]`, `--pages`, `--repeat`, `--title`, `--text` | `preset`, `pages`, `repeat`, `title`, `text` | Choose preset, minimum page count, repeat body to fill pages, custom heading/text |
| **Page Layout** | `--paper`, `--orientation`, `--font`, `--accent`, `--margin` | `pageSize` (`a4`\|`a3`\|`a5`\|`letter`\|`legal`\|`tabloid`), `orientation` (`portrait`\|`landscape`), `font` (`helvetica`\|`times`\|`courier`), `accent` (hex), `margin` (pt) | Full paper geometry and typography control |
| **Rich Content Blocks** | `--paragraphs`, `--table ROWSxCOLS`, `--chart KIND:POINTS`, `--image WxH`, `--list ITEMS`, `--fields N`, `--callouts`, `--columns COLSxPARAS` | `paragraphs`, `tables`, `charts`, `images`, `lists`, `keyValues`, `callouts`, `columns` | Mix prose, repeating-header tables, vector charts (`bar`/`line`/`area`), embedded images, bulleted lists, key-value blocks, tinted callouts, and multi-column layouts |
| **Chrome & Metadata** | `--watermark`, `--header`, `--footer`, `--no-page-numbers`, `--author`, `--subject`, `--keywords`, `-n`/`--count` | `watermark`, `header`, `footer`, `noPageNumbers`, `author`, `subject`, `keywords`, `count` | Diagonal page watermarks, running headers/footers, PDF Info dictionary, and batch synthesis |

### Usage Across CLI, Templates, JS & Rust

**CLI:**

```bash
ferrimock --seed 42 fake pdf invoice --pages 2 --table 6x3 --chart bar:8 --watermark COPY -o invoice.pdf
ferrimock fake image screenshot --size 1440x900 --dark --quality 90 -o app.jpg
ferrimock fake image identicon --size 256 --for ada -o avatar.png
```

**Tera Templates (`response.template`):**

```jinja
{{ fake_document(preset="invoice", pages=2, table_rows=6, table_columns=3, chart="bar:8", watermark="COPY") }}
{{ fake_document_data_uri(preset="receipt", font="courier") }}
{{ fake_image_photo(width=1200, height=420) }}
{{ fake_image_chart(kind="line", points=12) }}
{{ fake_image_identicon(seed=captures.id, size=128) }}
```

**Node/Bun (`services.fakePdf` & `services.fakeImage`):**

```ts
import { fake, services } from "ferrimock";

fake.setSeed(42);

const pdf = services.fakePdf({
  preset: "lab-report",
  pageSize: "letter",
  pages: 2,
  tables: ["5x3"],
  charts: ["line:10"],
  callouts: 1,
  watermark: "DRAFT",
  header: "Acme Labs",
  footer: "Confidential",
});

const img = services.fakeImage({
  imageType: "screenshot",
  width: 1440,
  height: 900,
  dark: true,
  imageFormat: "jpeg",
  quality: 85,
});
```

**Rust (`ferrimock::services::{fake_pdf, fake_image}`):**

```rust
use ferrimock::services::fake_image::{FakeImageRequest, generate_one};
use ferrimock::services::fake_pdf::{FakePdfRequest, generate_pdf};

let pdf = generate_pdf(&FakePdfRequest {
    preset: "report".into(),
    pages: 2,
    tables: vec!["4x3".into()],
    charts: vec!["bar:6".into()],
    watermark: Some("CONFIDENTIAL".into()),
    ..FakePdfRequest::default()
})?;

let png = generate_one(&FakeImageRequest {
    image_type: "blueprint".into(),
    width: 800,
    height: 600,
    ..FakeImageRequest::default()
})?;
```
