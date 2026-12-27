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
| `user` | command only | User object (name, email, id) | `{name, email, id, created_at}` |
| `address` | command only | Address object | `{street, city, state, zip, country}` |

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
| `date` | `fake_date()` | Full datetime (RFC3339) | `2024-01-15T10:30:45Z` |
| `time` | `fake_time()` | Time only | `10:30:45` |
| `iso_date` | `fake_iso_date()` | ISO date only | `2024-01-15` |
| `unix_timestamp` | `fake_unix_timestamp()` | Unix timestamp | `1705318245` |
| `relative_time` | `fake_relative_time()` | Relative time string | `2 hours ago` |

### Finance

| Name | Function | What | Example |
|---|---|---|---|
| `credit_card` | `fake_credit_card()` | Credit card number | `4532015112830366` |
| `currency_code` | `fake_currency_code()` | Currency code | `USD` |
| `currency_name` | `fake_currency_name()` | Currency name | `US Dollar` |
| `currency_symbol` | `fake_currency_symbol()` | Currency symbol | `$` |
| `price` | `fake_price()` | Random price | `42.99` |
| `amount` | `fake_amount()` | Formatted amount | `1,234.56` |

### Identifiers

| Name | Function | What | Example |
|---|---|---|---|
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
| `word` | `fake_word()` | Single word | `lorem` |
| `words` | `fake_words()` | Multiple words | `lorem ipsum dolor` |
| `sentence` | `fake_sentence()` | Sentence | `Lorem ipsum dolor sit amet.` |
| `paragraph` | `fake_paragraph()` | Paragraph | `Lorem ipsum dolor sit amet...` |
| `slug` | `fake_slug()` | URL-friendly slug | `lorem-ipsum-dolor` |
| `alphanumeric` | `fake_alphanumeric()` | Random alphanumeric string | `a1b2c3d4e5` |

### Web

| Name | Function | What | Example |
|---|---|---|---|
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
