# Images, Documents & Files

An endpoint that answers with an invoice, an avatar or an export needs a file. `ferrimock` makes one for each request, without a folder of fixtures: 38 kinds of images, 31 kinds of PDF, and 43 file formats from Word to MP4. They are drawn in the process, need no network, and are the same again with the same `--seed`.

```yaml
mocks:
  - id: invoice
    match: "GET /orders/:id/invoice"
    response:
      template: '{{ fake_file(name="invoice.pdf", data={"id": captures.id}) }}'

  - id: export
    match: "GET /export"
    response:
      template: '{{ fake_file(name="orders.xlsx", rows=200) }}'

  - id: avatar
    match: "GET /users/:id/avatar"
    response:
      template: '{{ fake_image_person(text=captures.id, width=256) }}'
```

The answer is the file itself, with its `Content-Type` unless the mock has one. In the middle of other text, such as a field of some JSON, use the function that ends in `_data_uri`.

<FileMaker />

## Files by their name

The name says the format, and mostly also what the file is about:

```bash
ferrimock fake file invoice.docx
ferrimock fake file customers.csv --rows 500
ferrimock fake file our-quarterly-report.pptx
ferrimock fake file sea.jpg --size 1600x900
ferrimock fake file invoice.eml
ferrimock fake file backup.zip --contains report.pdf --contains orders.csv
```

| | Formats | What the name can say |
|---|---|---|
| Documents | `pdf` `docx` `odt` `rtf` `html` `md` `txt` `epub` `pptx` | One of the [kinds of documents](#documents), or `cv`, `deck`, `agreement` |
| Tables | `xlsx` `csv` `tsv` `json` `ndjson` `yaml` `xml` `sql` | `orders`, `customers`, `products`, `transactions`, `employees`, `inventory`, `measurements` |
| Images | `png` `jpeg` `webp` `gif` `bmp` `ico` `svg` | One of the [kinds of images](#images), or a style such as `sea` |
| Sound | `wav` `mp3` | `melody`, `tone`, `noise`, `silence` for a WAV. An MP3 is silent and has a title, an artist and a cover |
| Film | `mp4` `mov` | Its title. It shows a clock and a bar that fills up, and has no sound |
| Messages | `eml` `ics` `vcf` | `invoice.eml` brings a PDF that says the same as the message |
| Maps | `geojson` `kml` `gpx` | |
| Text | `srt` `vtt` `log` `env` | |
| Archives | `zip` `tar` `tar.gz` `gz` | `orders.csv.gz` has `orders.csv` in it |
| Other | `bin` | Random bytes |

`--about` says it where the name does not. `ferrimock fake list --category file` has all formats.

An Excel file has amounts, dates and numbers as what they are, filters, a header that stays, and sums that are formulas.

## Made of your data

`data` is what the file is about. Fields are found by the names that APIs give them, and what is missing is made up to go with the rest:

```bash
curl -s localhost:3000/orders/42 | ferrimock fake file invoice.pdf --data -
ferrimock fake file things.xlsx --data '[{"sku": "A-1", "price": 2.5}, {"sku": "B-2", "price": 4}]'
ferrimock fake file week.ics --data '[{"title": "Stand-up", "start": "2027-03-01T09:00:00Z"}]'
ferrimock fake image chart --style donut --data '{"North": 12, "South": 30}' -o share.svg
```

In a mock, that can be the request: `fake_file(name="receipt.pdf", data=body_json)`.

`locale` decides whose names, addresses, money and dates a document has: `en-US`, `en-GB`, `fr-FR`, `de-DE`, `es-ES`, `ja-JP`, `pt-BR` or `nl-NL`. The headings stay English.

## Files of your own

`file` takes a path beside the mock file. One that is a folder, or ends with `/`, serves all that is in it, by what the `*` stands for:

```yaml
mocks:
  - id: video
    match: "GET /intro.mp4"
    response: { file: media/intro.mp4 }

  - id: site
    match: "GET /app/*"
    response: { file: dist/ }

  # What the folder does not have goes to the next mock, such as the page of an app.
  - id: page
    priority: 50
    match: "GET /app/*"
    response: { file: dist/index.html }
```

They are served as a file server does it, whether the mocks run in `ferrimock serve`, in the proxy, in Node or in a page:

- **`Content-Type`** by the extension, unless the mock names one.
- **`Range`** gets the part it asks for, with `206`, so that players can seek and downloads go on where they stopped.
- **`ETag` and `Last-Modified`**, and `304` for a client that has the file already.
- **`HEAD`** is answered by the mock for `GET`, from `ferrimock serve`.

Files of up to 16 MB are held in memory and shared by all requests. Larger ones stay on the disk and are sent as they are read. Nothing outside the folder is served, through `..` or a link.

`chaos: { faults: [{ type: throttle, rate: 1, bytes_per_sec: 100000 }] }` makes a download slow, and `truncate_body` breaks it off. See [Chaos](/concepts/chaos-and-times).

## Uploads

`match.files` and `match.form` look into a form, and a template has what they found as `files` and `form`:

```yaml live
mocks:
  - id: too-large
    priority: 120
    match:
      POST: /avatar
      files: { avatar: { min_size: 5MB } }
    response: { status: 413, json: { error: too large } }

  - id: avatar
    match:
      POST: /avatar
      files: { avatar: { type: "image/*" } }
    response:
      status: 201
      template: |
        { "stored": {{ files[0].name | json_encode }}, "size": {{ files[0].size }},
          "note": {{ form.note | default(value="none") | json_encode }} }

  - id: not-an-image
    priority: 50
    match: "POST /avatar"
    response: { status: 415, json: { error: an image is needed } }
```

```http
### An image
POST /avatar
Content-Type: multipart/form-data; boundary=x

--x
Content-Disposition: form-data; name="note"

hello
--x
Content-Disposition: form-data; name="avatar"; filename="me.svg"
Content-Type: image/svg+xml

<svg xmlns="http://www.w3.org/2000/svg"/>
--x--

### Some text
POST /avatar
Content-Type: multipart/form-data; boundary=x

--x
Content-Disposition: form-data; name="avatar"; filename="notes.txt"
Content-Type: text/plain

not an image
--x--
```

A file is told by the name of its field, or `*` for any, and by any of these:

| | |
|---|---|
| `name` | Its name, or `~regex` |
| `type` | Its media type, such as `image/png` or `image/*` |
| `min_size`, `max_size` | How large it is, such as `5MB`, `10KiB` or `2048` |

In a template, `files` is a list of `{ field, name, type, size, text }`, where `text` is there for a text of up to 64 kB. `form` has the other fields, and a field that was sent twice is a list. A form that is not `multipart` has a `form` as well: `match: { POST: /login, form: { user: ada } }`.

In JavaScript, `await request.formData()` is what it is in any handler.

## Bodies in pieces

A handler may answer with a `ReadableStream`, and its client gets each piece when it is written. That goes for handlers in Node and for mock files in JavaScript, in `ferrimock serve` and in the proxy:

```ts
import { delay, http, HttpResponse } from "ferrimock";

http.get("/report.ndjson", () => {
  let row = 0;
  const rows = new ReadableStream({
    async pull(controller) {
      if (row === 5) return controller.close();
      await delay(200);
      controller.enqueue(new TextEncoder().encode(`${JSON.stringify({ row: row++ })}\n`));
    },
  });
  return new HttpResponse(rows, { headers: { "content-type": "application/x-ndjson" } });
});
```

A client that hangs up cancels the stream. In YAML, `sse:` sends events with a `delay` between them.

## Files for testing uploads

```bash
ferrimock fake file photo.jpg --bytes 5MB
ferrimock fake file photo.jpg --bytes 5000001 -o too-large.jpg
ferrimock fake file scan.pdf --fault truncated
```

`--bytes` makes a file of exactly that size, which still opens, so that both sides of a limit can be tested. `--fault` makes one that does not open: `truncated` breaks off, `corrupt` has the right start and wrong content, and `empty` has no bytes.

## Images

![A photo, portraits, products, a dish, screens, charts, a map, a floor plan, a logo and more](/fake/images.webp)

| Kind | Styles |
|---|---|
| `person` | The same portrait for the same `text` |
| `photo` | `mountains` `sea` `city` `forest` `desert` `night` |
| `product` | `bottle` `mug` `lamp` `box` `chair` `phone` `shoe` `book` |
| `food` | `pizza` `salad` `soup` `cake` |
| `chart` | `bar` `grouped` `stacked` `line` `area` `pie` `donut` `scatter` `radar` `gauge` `candlestick` `funnel` `sparkline` |
| `screenshot` | `dashboard` `table` `login` `chat` `editor` `phone` |
| `logo` `icon` `banner` `cover` `card` `badge` `signature` | See `ferrimock fake list --category image --long` |
| `map` `floorplan` `blueprint` `diagram` `heatmap` `waveform` | |
| `code` `terminal` `pattern` `empty` | |
| `document` `scan` | A page of a document, by `style`, such as `invoice` |
| `qr` `barcode` | Codes that scan, of `text` |
| `placeholder` `avatar` `identicon` `gradient` `mesh` `plasma` `noise` `checkerboard` `stripes` `text` `solid` | |

```jinja live
{{ fake_image_chart(style="line", title="Visitors", dark=true, width=720,
     data={"Mon": 3, "Tue": 5, "Wed": 4, "Thu": 9}) }}
```

```jinja
{{ fake_image(kind="product", style="chair", width=800) }}
{{ fake_image_chart(style="line", title="Visitors", data=[3, 5, 4, 9], dark=true) }}
{{ fake_image_logo(text="Acme", format="svg") }}
{{ fake_image_data_uri(kind="person", text=captures.id) }}
```

`format` is `png`, `jpeg`, `webp`, `gif`, `bmp`, `ico` or `svg`. With one side given, the other follows. A style or an argument that does not exist is an error that lists those that do.

## Documents

![An invoice, a report, a newsletter, an itinerary, a form, a laboratory report, a menu and a manual](/fake/documents.webp)

`invoice`, `quote`, `credit-note`, `purchase-order`, `packing-slip`, `receipt`, `statement`, `payslip`, `timesheet`, `contract`, `nda`, `policy`, `letter`, `memo`, `minutes`, `report`, `paper`, `slides`, `newsletter`, `manual`, `book`, `resume`, `certificate`, `form`, `lab-report`, `prescription`, `menu`, `itinerary`, `ticket`, `record`, `plain`.

What is in one agrees with itself: lines add up, the tax is that of the country, and the balance of a statement follows from its entries. `record` shows any JSON as it is.

`ferrimock fake pdf` has more to say about the page:

| | Options |
|---|---|
| Content | `--title`, `--text`, `--data`, `--locale`, `--paragraphs`, `--table 6x3`, `--chart bar:8`, `--image 960x280`, `--list 4`, `--fields 3`, `--callouts`, `--columns 2x4` |
| Page | `--pages`, `--repeat`, `--paper`, `--orientation`, `--font`, `--accent`, `--margin`, `--watermark`, `--header`, `--footer`, `--no-page-numbers` |
| File | `--scanned` for pictures of the pages without text, `--password`, `--author`, `--subject`, `--keywords` |

```bash
ferrimock --seed 42 fake pdf invoice --locale de-DE --watermark COPY -o invoice.pdf
ferrimock fake pdf contract --scanned -o signed.pdf
ferrimock fake pdf report --pages 4 --chart bar:8 --password secret -o report.pdf
```

Headings are bookmarks, and the fields of a `form` can be filled in. Text may be in Latin, Greek or Cyrillic letters. There are no glyphs for Chinese, Japanese, Korean, Arabic or Hebrew.

In templates it is `fake_document(preset="invoice", ...)`, with `chart="bar:8"`, `table_rows` and `table_columns`.

## Node and Bun

```ts
import { fake, services } from "ferrimock";

fake.setSeed(42);

const file = services.fakeFile({ name: "orders.xlsx", rows: 200 });
const { name, mimeType, bytes } = file; // bytes is a Buffer

const pdf = services.fakePdf({ preset: "invoice", data: { id: 42 }, locale: "de-DE" });
const image = services.fakeImage({ type: "chart", style: "donut", data: { North: 12, South: 30 } });
```

In a handler:

```ts
import { http, HttpResponse, services } from "ferrimock";

http.get("/export", () => {
  const { bytes, mimeType } = services.fakeFile({ name: "orders.csv" });
  return new HttpResponse(bytes, { headers: { "content-type": mimeType } });
});
```

## Rust

```rust
use ferrimock::services::fake_file::{FakeFileRequest, generate_file};

let file = generate_file(&FakeFileRequest {
    name: "invoice.docx".into(),
    ..FakeFileRequest::default()
})?;
```

`fake_image::generate_one` and `fake_pdf::generate_pdf` are beside it. All of it is behind the feature `fake-media`, which is on by default.

## Over HTTP

`ferrimock fake serve` answers `/fake/file/invoice.docx`, `/fake/image/photo?style=sea&width=800` and `/fake/pdf?preset=report`, for whatever takes a URL.
