# Fake Data Generators

Every generator is a template function and a command:

```yaml
mocks:
  - id: user
    match: "GET /api/users/:id"
    response:
      headers: { content-type: application/json }
      template: |
        { "name": {{ fake_name() | json_encode }}, "email": {{ fake_email() | json_encode }} }
```

```bash
ferrimock fake data email -n 5
```

`--seed 42` gives the same values on every run. [Images and PDFs](/concepts/templates-and-fake-data) have a page of their own.

## Generators

### Company

| Name | Function | What | Example |
|---|---|---|---|
| `product_name` | `fake_product_name()` | Name of a product | `Compact Oak Lamp` |
| `company` | `fake_company()` | Company name | `TechCorp Industries` |
| `company_suffix` | `fake_company_suffix()` | Company suffix | `Inc.` |
| `job_title` | `fake_job_title()` | Job title/profession | `Software Engineer` |
| `industry` | `fake_industry()` | Industry name | `Technology` |
| `job_field` | `fake_job_field()` | Job field | `Engineering` |
| `job_position` | `fake_job_position()` | Job position level | `Manager` |
| `job_seniority` | `fake_job_seniority()` | Seniority level | `Senior` |

### Composite

| Name | Function | What | Example |
|---|---|---|---|
| `array` | `fake_array()` | List of what another generator makes | `[...]` |
| `person` | `fake_person()` | Somebody: name, email, username, phone and birthdate that agree | `{ name, email, username, ... }` |
| `order` | `fake_order()` | Order with lines, tax and a total that adds up | `{ number, items, total, ... }` |
| `product` | `fake_product()` | Product with a price and stock | `{ sku, name, price, ... }` |
| `transaction` | `fake_transaction()` | Payment, refund or transfer | `{ type, status, amount, ... }` |
| `user` | `fake_user()` | User object (name, email, id) | `{name, email, id, created_at}` |
| `address` | `fake_address()` | Address object | `{street, city, state, zip, country}` |

### Contact

| Name | Function | What | Example |
|---|---|---|---|
| `email` | `fake_email()` | Email address | `john.smith@example.com` |
| `free_email` | `fake_free_email()` | Free email (gmail, yahoo) | `john.smith@gmail.com` |
| `phone` | `fake_phone()` | Phone number | `(415) 555-0137` |
| `cell_phone` | `fake_cell_phone()` | Cell phone number | `(628) 555-0184` |

### Datetime

| Name | Function | What | Example |
|---|---|---|---|
| `iso_date_offset` | `fake_iso_date_offset()` | Day so far from today | `2026-03-17` |
| `now_plus` | `now_plus()` | The moment, and so much later | `2026-03-17T09:41:22Z` |
| `now_minus` | `now_minus()` | The moment, and so much earlier | `2026-03-17T09:41:22Z` |
| `timestamp` | `fake_timestamp()` | Moment, as RFC 3339 has it | `2026-03-17T09:41:22Z` |
| `birthdate` | `fake_birthdate()` | Day somebody was born | `1987-05-23` |
| `date_between` | `fake_date_between()` | Day from one to another | `2026-03-17` |
| `date` | `fake_date()` | Full datetime (RFC3339) | `2024-01-15T10:30:45Z` |
| `time` | `fake_time()` | Time only | `10:30:45` |
| `iso_date` | `fake_iso_date()` | ISO date only | `2024-01-15` |
| `unix_timestamp` | `fake_unix_timestamp()` | Unix timestamp | `1705318245` |
| `relative_time` | `fake_relative_time()` | Relative time string | `2 hours ago` |

### Finance

| Name | Function | What | Example |
|---|---|---|---|
| `iban` | `fake_iban()` | IBAN with right check digits | `DE75512108001245126199` |
| `bic` | `fake_bic()` | BIC of a bank | `KRTZDEFF` |
| `card_expiry` | `fake_card_expiry()` | Month and year a card ends with | `09/29` |
| `cvv` | `fake_cvv()` | Three digits on the back of a card | `417` |
| `credit_card` | `fake_credit_card()` | Credit card number | `4532015112830366` |
| `currency_code` | `fake_currency_code()` | Currency code | `USD` |
| `currency_name` | `fake_currency_name()` | Currency name | `US Dollar` |
| `currency_symbol` | `fake_currency_symbol()` | Currency symbol | `$` |
| `price` | `fake_price()` | Random price | `42.99` |
| `amount` | `fake_amount()` | Formatted amount | `1,234.56` |

### Identifiers

| Name | Function | What | Example |
|---|---|---|---|
| `hex` | `fake_hex()` | Hexadecimal digits | `3f2a9c1b` |
| `sha1` | `fake_sha1()` | SHA-1 hash | `2fd4e1c67a2d28fced849ee1bb76e7391b93eb12` |
| `sku` | `fake_sku()` | Stock number | `KTR-48213` |
| `ulid` | `fake_ulid()` | ULID, which sorts by time | `01JG2M4W8Z7Q3R5T6V8X9Y0ABC` |
| `uuid_v7` | `fake_uuid_v7()` | UUID of version 7, which sorts by time | `01941a2e-7c3b-7d1f-9a4e-2b6c8d0e1f3a` |
| `nanoid` | `fake_nanoid()` | Nano ID | `V1StGXR8_Z5jdHi6B-myT` |
| `ean13` | `fake_ean13()` | Number of a product's barcode, with its check digit | `4006381333931` |
| `uuid` | `fake_uuid()` | UUID v4 | `550e8400-e29b-41d4-a716-446655440000` |
| `token` | `fake_token()` | 32-char token | `a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6` |
| `numeric_id` | `fake_numeric_id()` | Numeric ID (10-13 digits) | `1234567890123` |
| `short_hash` | `fake_short_hash()` | Short hash (git-style) | `a1b2c3d` |
| `sha256` | `fake_sha256()` | SHA-256 hash | `3f78c4d0f5e6a7b8...` |
| `md5` | `fake_md5()` | MD5 hash | `d41d8cd98f00b204...` |
| `base64` | `fake_base64()` | Base64 string | `SGVsbG8gV29ybGQ=` |
| `jwt` | `fake_jwt()` | JSON Web Token that decodes | `eyJhbGciOi...` |
| `isbn` | `fake_isbn()` | ISBN-10 | `0-306-40615-2` |
| `isbn13` | `fake_isbn13()` | ISBN-13 | `978-0-123-45678-6` |
| `etag` | `fake_etag()` | Opaque part of an HTTP ETag | `3f2a9c1be07d4456` |

### Identity

| Name | Function | What | Example |
|---|---|---|---|
| `name` | `fake_name()` | Full name (first + last) | `John Smith` |
| `first_name` | `fake_first_name()` | First name only | `John` |
| `last_name` | `fake_last_name()` | Last name only | `Smith` |
| `username` | `fake_username()` | Username | `john_smith42` |
| `password` | `fake_password()` | Random password | `xK9*mP2_vL` |
| `title` | `fake_title()` | Title (Mr., Mrs., Dr.) | `Mr.` |
| `suffix` | `fake_suffix()` | Name suffix (Jr., Sr., III) | `Jr.` |

### Internet

| Name | Function | What | Example |
|---|---|---|---|
| `api_url` | `fake_api_url()` | URL of an endpoint | `https://api.example.com/v2/documents/6737` |
| `download_url` | `fake_download_url()` | Long URL of a download | `https://dl.example.com/d/1/...` |
| `file_download_url` | `fake_file_download_url()` | URL of a file | `https://cdn.example.com/files/...` |
| `pagination_url` | `fake_pagination_url()` | URL of a page | `https://api.example.com/v1/items?page=35&limit=31` |
| `pagination_url_offset` | `fake_pagination_url_offset()` | URL of a page by its offset | `https://api.example.com/v1/items?offset=40&limit=20` |
| `search_url` | `fake_search_url()` | URL of a search | `https://api.example.com/v1/search?q=harbor` |
| `user_agent_modern` | `fake_user_agent_modern()` | User agent of a browser of today | `Mozilla/5.0 ...` |
| `webhook_url` | `fake_webhook_url()` | URL of a webhook | `https://webhooks.example.com/callbacks/user.created` |
| `url` | `fake_url()` | Full URL | `https://harbor.example.com/north-summit` |
| `domain` | `fake_domain()` | Domain name | `harbor.example.com` |
| `ipv4` | `fake_ipv4()` | IPv4 address | `192.168.1.1` |
| `ipv6` | `fake_ipv6()` | IPv6 address | `2001:db8:85a3:8d3:1319:8a2e:370:7348` |
| `mac_address` | `fake_mac_address()` | MAC address | `00:1A:2B:3C:4D:5E` |
| `user_agent` | `fake_user_agent()` | Browser user agent | `Mozilla/5.0...` |
| `color` | `fake_color()` | Hex color code | `#FF5722` |

### Location

| Name | Function | What | Example |
|---|---|---|---|
| `building_number` | `fake_building_number()` | Number of a house | `1548` |
| `postal_code` | `fake_postal_code()` | Postal code | `90210` |
| `secondary_address` | `fake_secondary_address()` | Second line of an address | `Apt. 42` |
| `street` | `fake_street()` | Street name | `Main Street` |
| `street_address` | `fake_street_address()` | Full street address | `4821 Harbor Lane` |
| `city` | `fake_city()` | City name | `New York` |
| `state` | `fake_state()` | State name | `California` |
| `state_abbr` | `fake_state_abbr()` | State abbreviation | `CA` |
| `zip` | `fake_zip()` | ZIP code | `90210` |
| `country` | `fake_country()` | Country name | `United States` |
| `country_code` | `fake_country_code()` | Country code | `US` |
| `latitude` | `fake_latitude()` | Geographic latitude | `40.712800` |
| `longitude` | `fake_longitude()` | Geographic longitude | `-74.006000` |

### Text

| Name | Function | What | Example |
|---|---|---|---|
| `pattern` | `fake_pattern()` | Text that a regular expression matches | `KTR-4821` |
| `csv` | `fake_csv()` | Table as CSV, a generator for each column | `id,name,email` |
| `xml` | `fake_xml()` | Table as XML | `<items><item>...` |
| `html` | `fake_html()` | Article in HTML | `<h1>...</h1>` |
| `markdown` | `fake_markdown()` | Article in Markdown | `# ...` |
| `word` | `fake_word()` | Single word | `lorem` |
| `words` | `fake_words()` | Multiple words | `lorem ipsum dolor` |
| `sentence` | `fake_sentence()` | Sentence | `Lorem ipsum dolor sit amet.` |
| `paragraph` | `fake_paragraph()` | Paragraph | `Lorem ipsum dolor sit amet...` |
| `slug` | `fake_slug()` | URL-friendly slug | `lorem-ipsum-dolor` |
| `alphanumeric` | `fake_alphanumeric()` | Random alphanumeric string | `a1b2c3d4e5` |

### Web

| Name | Function | What | Example |
|---|---|---|---|
| `api_endpoint` | `fake_api_endpoint()` | Path of an endpoint | `/api/v2/tasks/6737` |
| `api_version` | `fake_api_version()` | Version of an API | `v5.1.9` |
| `resource_path` | `fake_resource_path()` | Path of a resource | `/posts/1586` |
| `semver_prerelease` | `fake_semver_prerelease()` | Version of a prerelease | `1.5.29-rc.8` |
| `status_message` | `fake_status_message()` | Message of a status | `Unauthorized` |
| `boolean` | `fake_boolean()` | Random boolean | `true` |
| `filename` | `fake_filename()` | Filename with extension | `document.pdf` |
| `file_size` | `fake_file_size()` | File size in bytes | `1048576` |
| `mime_type` | `fake_mime_type()` | MIME type | `application/json` |
| `file_extension` | `fake_file_extension()` | File extension | `pdf` |
| `version` | `fake_version()` | Semantic version | `1.2.3` |
| `semver` | `fake_semver()` | Semantic version | `1.2.3` |
| `hex_color` | `fake_hex_color()` | Hex color | `#FF5722` |
| `rgb_color` | `fake_rgb_color()` | RGB color | `rgb(255, 87, 34)` |
| `locale` | `fake_locale()` | Locale code | `en-US` |
| `timezone` | `fake_timezone()` | Timezone name | `America/New_York` |
| `number` | `fake_number()` | Random integer | `42` |
| `float` | `fake_float()` | Random float | `3.14159` |
| `digit` | `fake_digit()` | Single digit (0-9) | `7` |
