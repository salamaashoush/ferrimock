# Changelog

All notable changes to this project will be documented in this file.

## [0.16.2] - 2027-01-02

### Bug Fixes

- *(world)* A new year makes no clock stale ([a8d2a72](https://github.com/ferri-land/ferrimock/commit/a8d2a720c568a822558a48773475efb495bae3e8))

### Build

- Move to ferrijs 0.17 ([f966c28](https://github.com/ferri-land/ferrimock/commit/f966c2806ac3ae949f15f0016cba7169aaf2caed))

## [0.16.1] - 2026-12-31

### Bug Fixes

- *(match)* A parameter without a value is there ([49bc017](https://github.com/ferri-land/ferrimock/commit/49bc0175145ea03ab7a3ace33dce02b3da3e30e1))
- *(scripting)* The key of a record or a machine may be a number ([004c911](https://github.com/ferri-land/ferrimock/commit/004c911713dc20a5d71180baca22f551334cc2bf))
- *(serve)* A HEAD request is counted once ([02f2cdf](https://github.com/ferri-land/ferrimock/commit/02f2cdfed06a99b4af02ef3d7bbe89ece3a9792c))

## [0.16.0] - 2026-12-31

### Build

- Ferrijs 0.16, and the latest crates ([ddad425](https://github.com/ferri-land/ferrimock/commit/ddad425a2bd9a946548bd5cf5376d8382a847da6))

### Features

- A host embeds what the commands do, without the CLI ([111912c](https://github.com/ferri-land/ferrimock/commit/111912c9193a7247ca03583100e3cc5727abe356))

### Miscellaneous

- The repository is ferri-land/ferrimock ([2788b74](https://github.com/ferri-land/ferrimock/commit/2788b74e4e875feecec27271a3bb5e42ca1ddc89))

### Performance

- *(fake)* A picture is not encoded to be decoded again ([2838aa8](https://github.com/ferri-land/ferrimock/commit/2838aa8072a862f44bce7cc42dacc95f786d915e))
- *(fake)* The font has one weight ([600f46d](https://github.com/ferri-land/ferrimock/commit/600f46d99ae106158b4c75addac33e32b35335ec))
- *(config)* Mock files are read by one reader ([48888ff](https://github.com/ferri-land/ferrimock/commit/48888ffa7e3fe2fda8849ad08a99a63b360eba9f))

## [0.15.1] - 2026-12-28

### Bug Fixes

- *(recorder)* Recordings in one directory keep all their mocks ([0323c64](https://github.com/salamaashoush/ferrimock/commit/0323c64035340475fd03ae6475005c8a0d8cee31))
- *(registry)* A file does not replace the mocks of another ([2758601](https://github.com/salamaashoush/ferrimock/commit/275860180465f1c01244f1d1c2ea7e010df52f67))
- *(cli)* Import keeps the bodies of earlier imports, and reads archives ([90068bf](https://github.com/salamaashoush/ferrimock/commit/90068bf234fb2bad48037c23548911cf6e0364a4))

### Documentation

- *(site)* A landing page that shows what ferrimock does ([30fdf41](https://github.com/salamaashoush/ferrimock/commit/30fdf412540dce37de5f0a1f4989cd5cfb554ae5))
- *(site)* The landing page is about the whole product ([b03fbc5](https://github.com/salamaashoush/ferrimock/commit/b03fbc50e61ab32720346afb1c78dfd4afaadc60))
- *(site)* The requests in the hero are about one order ([e639be4](https://github.com/salamaashoush/ferrimock/commit/e639be4a841fa1df24ad5401a1a455ef0a6bf6e5))

## [0.15.0] - 2026-12-28

### Bug Fixes

- *(server)* Localhost answers over IPv6 too ([7c1b032](https://github.com/salamaashoush/ferrimock/commit/7c1b032a0ab853d1796269bf16978fbb804b241e))
- *(examples)* The shipped mocks answer as they say ([18add2d](https://github.com/salamaashoush/ferrimock/commit/18add2dd6a2889af819655ca04917619c76364b9))
- *(fake)* Generators give what they are named for ([5a75dfc](https://github.com/salamaashoush/ferrimock/commit/5a75dfc1a53de043ca38b92cdc662b8790b479b6))
- *(consolidator)* Keep what the recording shows ([4525c5d](https://github.com/salamaashoush/ferrimock/commit/4525c5d925c69efdb2e2c639708b3c250e614d7b))
- *(consolidator)* A few values that recur stay those, and null comes back ([f682a13](https://github.com/salamaashoush/ferrimock/commit/f682a13102a66cd4e86b0bbbecaa9f2900617925))
- *(proxy)* Servers that speak HTTP/2 answer, and are recorded whole ([b41c678](https://github.com/salamaashoush/ferrimock/commit/b41c6785c100c416fda1d2857ad1c41ad7208fa3))
- The browser build, and Node generators by their names ([7c54c6c](https://github.com/salamaashoush/ferrimock/commit/7c54c6cacb0a2cee390fafdb07bea468ad57909b))
- *(consolidator)* Answers under json are compared like text ([ba4759f](https://github.com/salamaashoush/ferrimock/commit/ba4759fb1ee296596cb81968595c65473a8b0eb9))
- *(graphql)* A name after ~ is a regular expression ([9091381](https://github.com/salamaashoush/ferrimock/commit/9091381f41742aa780ef93142c2c6ed5023cbb3f))
- *(fake)* Time zones have their present names ([f94b6eb](https://github.com/salamaashoush/ferrimock/commit/f94b6eb93a5ff104f9b26b89c63b65dc540cf686))
- Every feature builds without the others ([20c8ef0](https://github.com/salamaashoush/ferrimock/commit/20c8ef09ef495c555a0f598d896a3b760744ab0d))

### Build

- Run scripts on ferrijs 0.15 ([3c213cf](https://github.com/salamaashoush/ferrimock/commit/3c213cfde52ef3661ae0bf46c8938c8954a9a422))

### Documentation

- A playground, and samples that run in the page ([358bc14](https://github.com/salamaashoush/ferrimock/commit/358bc149ebec2cf317f5c9b52a7d8d8cb34048c0))
- The playground is a workbench ([ff48718](https://github.com/salamaashoush/ferrimock/commit/ff4871856f2ae1b534cbc86201829bf782d4197a))
- One format in every page, sample and example ([4945ca7](https://github.com/salamaashoush/ferrimock/commit/4945ca7a4cf73a614318b538f994d3d1f8422547))

### Features

- *(scripting)* Handlers of a script are values, as in MSW ([fba79fe](https://github.com/salamaashoush/ferrimock/commit/fba79febf19b8b01002dbbb899adc28b6757e639))
- *(scripting)* An embedder can match URLs and sockets as MSW does ([ba05105](https://github.com/salamaashoush/ferrimock/commit/ba051050015b8ffe64940ddfff1946685189407a))
- *(fake)* Records that agree, locales, and one table for all ([8f52de0](https://github.com/salamaashoush/ferrimock/commit/8f52de08c00e9b0831ba651b44ca23285b60c4cb))
- *(recorder)* What is recorded is answered again, byte for byte ([02b9790](https://github.com/salamaashoush/ferrimock/commit/02b97907ff028adba8c83fee05e1748e7e46d987))
- *(world)* Records you give it, pages that end, errors as documented ([c9774a3](https://github.com/salamaashoush/ferrimock/commit/c9774a33cad2c02e4bde57fe5e7c2656efcdf10b))
- *(learn)* From the traffic of an API to one that remembers ([fe39abf](https://github.com/salamaashoush/ferrimock/commit/fe39abfe7b185de7f881aa49e600a9a92bc81826))
- *(cli)* Learn, and proxy --learn ([918c591](https://github.com/salamaashoush/ferrimock/commit/918c5914c9b5d234b9fd91418aff6f727c2996e2))
- *(learn)* What real APIs do, the Node service and the docs ([0542a16](https://github.com/salamaashoush/ferrimock/commit/0542a165e526076f80f23cc315a9e02311b25ff6))
- *(fake)* Pictures and documents that look like what they stand for ([7159b5b](https://github.com/salamaashoush/ferrimock/commit/7159b5b3c5132b33fc06f43fb65314e223eab6fb))
- *(fake)* Files of 43 formats, by their name ([ac610f7](https://github.com/salamaashoush/ferrimock/commit/ac610f70bc0e66023de290f4a1bdb1fe9bf371c7))
- *(files)* Files, folders, uploads and streams, the same on every host ([2ebaad7](https://github.com/salamaashoush/ferrimock/commit/2ebaad72f3ec6736cedb9c605bfcf960b5f603cb))
- *(uploads)* A place that takes files as S3, tus and Google do ([406329a](https://github.com/salamaashoush/ferrimock/commit/406329af59aca16e228b6e6b2df55ff0e1c3bd1a))
- *(learn)* Traffic becomes records, handlers and states ([c3fae14](https://github.com/salamaashoush/ferrimock/commit/c3fae14f41f0ac3d0b19bcab50ecad515713a31e))
- *(verify)* Forms are tried out, and plain template text is told ([191c41e](https://github.com/salamaashoush/ferrimock/commit/191c41e029c29e6a859b8e2090f1275698d2cdd2))
- *(config)* One way to write each thing, in files and in code ([e2e7477](https://github.com/salamaashoush/ferrimock/commit/e2e74775da67bfadd8cae2e8136537d1153fc4e5))

### Performance

- *(engine)* Routes go by segments, and a miss explains few mocks ([09d7779](https://github.com/salamaashoush/ferrimock/commit/09d777954e38d7338a2adc3f6068260a125e0e5a))
- *(engine)* A pattern without groups is matched once ([5d11c47](https://github.com/salamaashoush/ferrimock/commit/5d11c47cfdc33bfa252d6b0f9923b7dce1188c5b))

### Testing

- Fuzz targets and servers take what they find ([c0029c1](https://github.com/salamaashoush/ferrimock/commit/c0029c1d4f76e14a22bcdc3859d375de681c231f))
- *(fuzz)* The protocol target loads its mocks ([28bab58](https://github.com/salamaashoush/ferrimock/commit/28bab588ce4e274c941252ad2a3e63cbf9f6d26f))

## [0.14.0] - 2026-12-27

### Bug Fixes

- *(verify)* Say what a recording needs to be checked ([8c22d0c](https://github.com/salamaashoush/ferrimock/commit/8c22d0cdac279d88d56b2a918c082f4439ed5d70))
- *(verify)* Find leaked secrets by name in any spelling ([05155fe](https://github.com/salamaashoush/ferrimock/commit/05155fe0df68a034f3f3a2a9dd02f3ccc69c2dea))
- *(engine)* Match a glob on a path that ends in two dots ([1a5c839](https://github.com/salamaashoush/ferrimock/commit/1a5c839873c37cd03c4151d4707a3e4289f26bc4))
- *(ci)* The browser engine is built with the wasm-bindgen of Cargo.lock ([845089f](https://github.com/salamaashoush/ferrimock/commit/845089f20e429fe9a7aa9fb415702f4ae4e9abb9))

### CI

- A release asks for one Mac and not four ([14dc28d](https://github.com/salamaashoush/ferrimock/commit/14dc28dde87b5fdaf5f88686e710732b309fd603))

### Documentation

- What 0.14 asks of a Rust host, and a link rustdoc 1.101 refuses ([d574090](https://github.com/salamaashoush/ferrimock/commit/d5740903b13d4d630f64567095bc085cd8e753f3))

### Features

- *(scripting)* Give scripts the records of their registry ([b586ec8](https://github.com/salamaashoush/ferrimock/commit/b586ec8af3b454e245bbf05dc7824359e965e511))
- *(scripting)* Give each registry its own machine object ([acb8271](https://github.com/salamaashoush/ferrimock/commit/acb827116b06dfdf08d7a84b94ed275820c4d5fd))
- *(verify)* Prove the checks behind every proof ([2584da6](https://github.com/salamaashoush/ferrimock/commit/2584da6957e61931c136183ab246937aa1b27656))
- *(scripting)* The runtime's own Request, Response and Headers ([635477a](https://github.com/salamaashoush/ferrimock/commit/635477a89fa4a3724dd9c5f246ab6315209daba4))
- *(scripting)* AiResponse and McpResponse make HttpResponses ([6d26fec](https://github.com/salamaashoush/ferrimock/commit/6d26fec66a342de1b5d8a4d518f87425b2ee4816))

### Miscellaneous

- *(deps)* Ferrijs 0.14.0 at 6a0bb4b, and the latest crates ([74c8c2a](https://github.com/salamaashoush/ferrimock/commit/74c8c2a3de9a9c2d65702492fbf19cee045b3990))
- *(deps)* Ferrijs 0.14 from crates.io ([7e41fbc](https://github.com/salamaashoush/ferrimock/commit/7e41fbcfe4c65d13139bffb5182f0db992ae9227))
- Leave commit pins of ferrijs out of the changelog ([e34fff6](https://github.com/salamaashoush/ferrimock/commit/e34fff68f7cf72feda04fb00393260c808c150a5))

### Styling

- A borrow that Rust 1.101's clippy finds needless ([6805d61](https://github.com/salamaashoush/ferrimock/commit/6805d61dddc61b37035c16611c6a77cdf61fe9af))

### Testing

- Fuzz the parsers, the matcher and the patterns ([6aa1246](https://github.com/salamaashoush/ferrimock/commit/6aa1246c4b6cebe60a705cf4e8644d1dfa73ef64))

## [0.13.0] - 2026-12-23

### Bug Fixes

- *(cli)* Box command futures and run CLI on 8 MiB worker stack to prevent Windows debug stack overflow ([eaefef1](https://github.com/salamaashoush/ferrimock/commit/eaefef10fb1bec67a3dc1bcf31b25ccc79ad0388))
- *(node)* Type http and graphql resolvers, report mocked node:http ([59160dc](https://github.com/salamaashoush/ferrimock/commit/59160dce209ee960fd8e44641121fa990a68e4e1))
- *(ci)* Compile every feature pair and follow the new command line ([a549c0b](https://github.com/salamaashoush/ferrimock/commit/a549c0b606ba38d3009fc7e977eeb6da52bf0e15))
- *(ci)* Run cargo-deny on the installed toolchain ([dbf2e6c](https://github.com/salamaashoush/ferrimock/commit/dbf2e6c3a580de48adf2a88e10a99931c4a2c081))
- *(ci)* Repair the Windows and Node jobs of the nightly run ([ddb07b8](https://github.com/salamaashoush/ferrimock/commit/ddb07b8c1a3f962a225d302db790530575f64dae))
- *(spec)* Answer real API descriptions with what they declare ([84386d3](https://github.com/salamaashoush/ferrimock/commit/84386d300432daf82614b9c40c23b9445f85bd55))
- *(browser)* Answer requests that arrive while a page stops ([1b6d0bd](https://github.com/salamaashoush/ferrimock/commit/1b6d0bdf95829922e1f30ff2677299c2cbd16c9e))
- *(examples)* Start the Python server without a name lookup ([5fb01f0](https://github.com/salamaashoush/ferrimock/commit/5fb01f04cba17a4eed9a3d1cf066c11ff8506d11))

### CI

- Run macOS, Kani and the feature pairs every night ([6135e0f](https://github.com/salamaashoush/ferrimock/commit/6135e0f3ed08ab1757796f2981262a4ba23e1149))
- Test in browsers, and benchmark both versions on one machine ([b76fd17](https://github.com/salamaashoush/ferrimock/commit/b76fd17c34224f38312211519327dd4cbd7dde00))

### Documentation

- Rewrite guides and verification, replace the old docs folder ([07fae86](https://github.com/salamaashoush/ferrimock/commit/07fae86c770458bf3c71e853df8a5d4468cefb7e))
- *(site)* Show the loop on the landing page, redraw the logo ([140da56](https://github.com/salamaashoush/ferrimock/commit/140da56fa68996124177ebabb1440339a727f6c5))
- Repair two links that stopped the documentation build ([6e8e7d4](https://github.com/salamaashoush/ferrimock/commit/6e8e7d421a74ed2f6ef334b82ef919c49a120f9b))
- Measure against MSW 3 as well ([5e282bd](https://github.com/salamaashoush/ferrimock/commit/5e282bdb78ce1fe160d173c6a783bf678fe4f225))
- Cover everything that is new in 0.13 ([a8e1685](https://github.com/salamaashoush/ferrimock/commit/a8e16858666ae0235765b6a28e72f807aa309476))
- *(site)* Bring the landing page back, with its text corrected ([221ddf0](https://github.com/salamaashoush/ferrimock/commit/221ddf061a75c86e4b14d4ea0b725d678c175bd8))

### Features

- *(engine)* Decode URLs, slim the engine, move YAML to serde-saphyr ([85e8475](https://github.com/salamaashoush/ferrimock/commit/85e847574e976eef2e759c96c4c4ecf214ee48eb))
- *(verify)* Require evidence for every proof, add conformance testing ([b788f2e](https://github.com/salamaashoush/ferrimock/commit/b788f2ea75bbc9782fec39310ae6af7b173fc57d))
- *(cli)* One consistent command line ([644363d](https://github.com/salamaashoush/ferrimock/commit/644363dc34882f61ecebf25975bb4c204e86ef4b))
- Serve an API description as it is, and refuse misspelled keys ([1717d1a](https://github.com/salamaashoush/ferrimock/commit/1717d1a1eef32c4717ce59a718ce96dce243cb89))
- *(mcp)* Speak 2026-07-28 beside the versions with sessions ([6a4d112](https://github.com/salamaashoush/ferrimock/commit/6a4d112312743c297be1d50b419068118fdbaa7f))
- *(cli)* Annotate pull requests, and teach agents to use the checks ([e11ac96](https://github.com/salamaashoush/ferrimock/commit/e11ac96d424a162086432250193b3fdf1791b316))
- *(node)* Follow the API of MSW 3 ([5e4bcf4](https://github.com/salamaashoush/ferrimock/commit/5e4bcf4d00a2a5f6900bf9a36daa759ff1285c4c))
- Mock in the browser, and make records from types ([a0cd699](https://github.com/salamaashoush/ferrimock/commit/a0cd6996aef80ca6e701c498f54aa5dd67ed4671))

### Miscellaneous

- Turn Dependabot off [skip ci] ([1472e3c](https://github.com/salamaashoush/ferrimock/commit/1472e3ccdfd9d9b874d764323f4d316e480f9e46))
- *(deps)* Move to ferrijs 0.13 ([a170396](https://github.com/salamaashoush/ferrimock/commit/a170396c93880501b17e8874dee5c581c61fcc08))
- *(deps)* Move to ferrijs 0.13.1 ([77e0b19](https://github.com/salamaashoush/ferrimock/commit/77e0b19f2e46287aff23019d051fd5176558775c))

## [0.12.0] - 2026-12-18

### Bug Fixes

- *(engine)* Build dynamic headers once for the server and embedders ([983c4e2](https://github.com/salamaashoush/ferrimock/commit/983c4e2ada65656099bc5fca2cb3dca31b076ecd))
- *(template)* Compile plugin lookup only with scripting ([cdcfee2](https://github.com/salamaashoush/ferrimock/commit/cdcfee2fb3f5644717859ac3da8f4808821da86a))
- *(clippy)* Compare names in place instead of allocating a String ([9524f27](https://github.com/salamaashoush/ferrimock/commit/9524f27be74a143ffbe14aec9fd140c00eae55d8))
- *(cli)* Box the arguments of the largest subcommands ([c8c65e0](https://github.com/salamaashoush/ferrimock/commit/c8c65e0b1d89acf76d8e1bcb95eef4fb6e3d0e6a))
- *(docs)* Stop documenting the binary under the library's name ([4120670](https://github.com/salamaashoush/ferrimock/commit/4120670cd9f25350a0e613b358e901cac8e48f76))
- *(scripting)* Preserve host Request/Headers globals when mounting FerrimockExtension ([df9c010](https://github.com/salamaashoush/ferrimock/commit/df9c0102ab8c2c69e63f4ab60a3fa891863224a2))
- *(engine,world,mcp,validation)* Close 15 concurrency/protocol/validator bugs, add invariants AST, and internal formal proof suite ([ace56ba](https://github.com/salamaashoush/ferrimock/commit/ace56ba063bd5fae14dc79b5788209d27ce73ebf))
- *(verify,cli,napi,core)* Harden FV soundness, live safety guards, perf caching, and CLI/NAPI parity; remove dead smt module ([25a59bf](https://github.com/salamaashoush/ferrimock/commit/25a59bf407438069dc3449137d3668f6cb70e5cf))

### Documentation

- Tell hosts to fail an unknown MockAction, not forward it ([60a935e](https://github.com/salamaashoush/ferrimock/commit/60a935e3c09ecfcb86a97556f8bad9c9924fdf5f))
- A network error writes no status line, so say so ([04a952d](https://github.com/salamaashoush/ferrimock/commit/04a952da59232c24fe6958c4845d39df7fd56f12))
- *(site)* Add Rspress website, interactive landing page, 24-page docs corpus, and GitHub Pages workflow ([0e3946f](https://github.com/salamaashoush/ferrimock/commit/0e3946fab0ff0f4991c68332454bc7d05e11a01f))
- *(site)* Audit and deepen all 24 doc pages, fix API syntax, and link published sibling docs ([b11d173](https://github.com/salamaashoush/ferrimock/commit/b11d173e41936bc17b8eca3e583ad1b8d371cbb1))
- Add 0.11.0 to 0.12.0 upgrade notes ([477e97b](https://github.com/salamaashoush/ferrimock/commit/477e97b3f64f6324513a9fbe044d1a3bed56b182))

### Features

- *(engine,streaming,formal,playwright)* POST SSE presets, formal verifier, BodyMatcher::All, jitter faults, and public FerrimockExtension ([73a52aa](https://github.com/salamaashoush/ferrimock/commit/73a52aaaf81d4465bdabc58d71e6b513811f924a))
- *(ai,mcp,spec,har,napi,playwright)* 2026 AI/LLM/MCP mock kit, OpenAPI 3.0/3.1 contract validation, HAR diff, Playwright PatchUpstream, and setupServer parity ([a43a1b5](https://github.com/salamaashoush/ferrimock/commit/a43a1b526cc19960f13f5e06bb5c6e879916c146))
- *(chaos,times,proxy,mitm,vcr)* Deterministic seeded chaos, wait-free times, proxy streaming/SSE recording, forward CONNECT MITM, and VCR modes ([1347785](https://github.com/salamaashoush/ferrimock/commit/13477858f28079bc49269ad808ecd5afae24f07c))
- *(graphql,machines,scripting)* GraphQL AST/GET/batching/APQ/subscriptions, machine 409/guards/API/bindings, and public scripting embedder bridge ([41f09fc](https://github.com/salamaashoush/ferrimock/commit/41f09fcbef5c99712200cbd60b36b9f6afb468ee))
- *(mcp,ai,spec,dsl,cli)* Spec-driven serve: mcp with World & OpenAPI projection, unified Rust/QuickJS/NAPI/TS mcp & ai DSLs, stdio transport, introspect CLI, and MCP/AI recording & consolidation ([5bb2620](https://github.com/salamaashoush/ferrimock/commit/5bb26204bb2843706f82fce3c469e8573a010bc4))
- *(verify,cli,napi,core)* Add pure-Rust ferrimock-verify formal verification engine, ferrimock check CLI, and server.check() API ([af77e94](https://github.com/salamaashoush/ferrimock/commit/af77e94fffea5c418dc519e43c0e2e94283cd9d2))
- *(har,consolidator,fake,playwright,release)* Close #2 with HAR zip/gz & options, declarative profiles, unified fake catalogue, Playwright filters, and release pin checks ([a88f5e3](https://github.com/salamaashoush/ferrimock/commit/a88f5e35ec6b502023d93b86dfc0aaa9282109cd))

### Miscellaneous

- *(release)* Auto-update formula in salamaashoush/homebrew-tap ([d7369ed](https://github.com/salamaashoush/ferrimock/commit/d7369edba550b5c7d1bbb166894e5f2eeb3cbbc8))
- *(deps)* Upgrade ferrijs to 0.12.1 (oxc), rquickjs to 0.15, and all Rust and JS dependencies ([dc08d33](https://github.com/salamaashoush/ferrimock/commit/dc08d3377a6dcc9bdb606440da3e06ac547da2cf))
- Drop the unused workspace description ([44cab0a](https://github.com/salamaashoush/ferrimock/commit/44cab0afdc85e60d2bac0d6447cd7c341b996c9e))
- *(oss,ci,site)* Add OSS community files, polish crate/npm metadata, remove hero version, and pass all CI gates ([0354098](https://github.com/salamaashoush/ferrimock/commit/0354098187d728cc96e615ace1a79c227e4210f1))

### Performance

- *(engine)* Wait-free ArcSwap routing snapshot, first-class HostMatcher, and sync NAPI fast path ([bae6b4f](https://github.com/salamaashoush/ferrimock/commit/bae6b4ff62ad5431b59d5692f4b08660174c483c))
- *(template,consolidator,world)* 3-tier fast templates, linear shape partitioning, zero-alloc JSONPath, and pre-bound QuickJS fake.* ([9432749](https://github.com/salamaashoush/ferrimock/commit/9432749d5371a1e955fbf4658de62e20325c2f3a))
- *(engine,consolidator,world)* Close Waves 1-3 gaps, drop formal.rs, add benches and registry isolation ([c0008e1](https://github.com/salamaashoush/ferrimock/commit/c0008e16690b550226ea739e10d0979e7b3b2533))

### Refactoring

- Replace chrono with jiff ([95248d1](https://github.com/salamaashoush/ferrimock/commit/95248d199a3423e47e6961fae8823ed4bd560d94))
- *(deps)* Split fake-media feature, drop tera-contrib, and fix crate hygiene ([3b7b7f4](https://github.com/salamaashoush/ferrimock/commit/3b7b7f4f90ec50d828716884dd9f7050674f7c51))
- *(mcp,ai)* Promote mcp/ to top-level protocol peer, unify match.{mcp,ai} and response.{mcp,ai}, add registry McpSessionStore and AiRequestInfo ([294deac](https://github.com/salamaashoush/ferrimock/commit/294deacb3a1362acd0a268d68d9e04156b223566))

### Testing

- *(proxy)* Pin passthrough and fall-through through the proxy ([f93f327](https://github.com/salamaashoush/ferrimock/commit/f93f327bedb3f4901cee7845f24af846fc43754d))

### Design

- *(site)* Create original Precision Signal Lab identity, Split-Prism logo, interactive wire simulator, and FV playground ([2034cd7](https://github.com/salamaashoush/ferrimock/commit/2034cd7d554635204c491ab3775319a60a9a1f74))

### Merge

- Replace chrono with jiff (PR #5) on top of ferrijs 0.12.1 ([6eec3eb](https://github.com/salamaashoush/ferrimock/commit/6eec3eb73f552fa915e183a5064470db5d2f6aa1))

## [0.11.0] - 2026-11-03

### Bug Fixes

- Satisfy rustdoc and clippy on the current nightly ([530275e](https://github.com/salamaashoush/ferrimock/commit/530275e194140a7625d7fe45849e151aba497ebf))
- Use Option::map_or_default where clippy now asks for it ([5e18b86](https://github.com/salamaashoush/ferrimock/commit/5e18b86f6056a0e9a5ad80b0fec940d856bca011))
- *(engine)* Give try_match_parts the server's handler semantics ([74b5e70](https://github.com/salamaashoush/ferrimock/commit/74b5e708f76322d7867d411730995c8eb27a2fd5))
- *(release)* Bump ferrimock-ml's ferrimock pin with the others ([21df501](https://github.com/salamaashoush/ferrimock/commit/21df5019ba6dd752ff36477dd0573b53302e75cf))

### CI

- Audit the graph a build reaches and raise the MSRV to 1.99 ([dc286b2](https://github.com/salamaashoush/ferrimock/commit/dc286b27314095e58c33b62bce4e7def68200f67))

### Refactoring

- *(engine)* Make MockAction non-exhaustive ([3db490a](https://github.com/salamaashoush/ferrimock/commit/3db490abe2077e150c9e0e57b87506642cfa4c81))

## [Unreleased]

The scripting lane now runs on the ferrijs runtime (`../ferrijs`, a path
dependency). Everything generic about running JavaScript came out of
ferrimock: the VM event loop, the interrupt deadline and its backstop, poison
detection, the rolldown bundler and its bytecode cache, `console`, and the
web-standard globals (`URL`, `URLSearchParams`, `FormData`, `File`, `Blob`,
`ReadableStream`). What stays is the MSW-shaped surface: `http`, `graphql`,
`HttpResponse`, `Request`, `Headers`, `sse`, `ws`, `fake`, `delay`, `world`.

### Refactoring

- *(scripting)* Host the mock realm on ferrijs. A mock script gets no
  filesystem, network, environment or system access and no `fetch`;
  `ferrimock` is the only importable module. `File.text()` now answers a
  Promise and `URLSearchParams.toString()` serialises a space as `+`, both per
  the WHATWG specs the runtime implements. A handler parked past its budget on
  a host await now poisons the file's engine like a runaway loop does; the
  bytecode cache validates inputs by mtime+size stamps rather than content
  hashes. `ScriptEngineConfig` is unchanged.

## [0.4.1] - 2026-09-06

### Bug Fixes

- *(create)* --template wrote a function that does not exist ([2971852](https://github.com/salamaashoush/ferrimock/commit/2971852fd194134682d10347e75b0d5db901df8f))

### Features

- *(cli)* Expose the mock and fake operations without clap ([9801a01](https://github.com/salamaashoush/ferrimock/commit/9801a01c66cfe5b52a64339795d0d117970acd55))

## [0.4.0] - 2026-08-25

Six breaking changes, all in the state machines and the world doctor added
since 0.3.0. Nothing in the mock engine, the templates or the recorder moved.
A `MockConfig` or `MockCollectionConfig` built field by field will not compile,
and neither will a `match` over `doctor::Check`. See
[UPGRADING.md](UPGRADING.md).

The headline feature is `ferrimock proxy`: the engine in front of a dev server
or a real backend, on one origin, answering from mocks and forwarding
everything else.

### Bug Fixes

- *(doctor)* Measure vocabulary where it means something, and how ([8728943](https://github.com/salamaashoush/ferrimock/commit/8728943379e7a3492db2f2e148205d70a86478a9))
- *(doctor)* A key is not a field that is never absent ([06631da](https://github.com/salamaashoush/ferrimock/commit/06631dad1fe8874cc4b7678cd8bbdda4066ad61b))
- *(doctor)* An id tracks creation, not every timestamp beside it ([de35969](https://github.com/salamaashoush/ferrimock/commit/de359694c42f1421355b0ed8d64ccc2308b21b04))
- *(doctor)* An enum needs enough draws before flat means flat ([61e9c2a](https://github.com/salamaashoush/ferrimock/commit/61e9c2ac26f605fafb501f15b76dcee49f068f5f))
- *(doctor)* A key numbers the census, it does not draw from a bound ([f919f20](https://github.com/salamaashoush/ferrimock/commit/f919f207a0897ad6149780276e3b939045e15745))
- *(doctor)* A date repeated is not a date drawn again ([251a388](https://github.com/salamaashoush/ferrimock/commit/251a388066a42bdfebd4c7ea13381446b8274e7a))
- *(doctor)* A floor set at the average skew cannot see half of what it draws ([51776c9](https://github.com/salamaashoush/ferrimock/commit/51776c9497992ee76c4331ca64bd98acbcca398e))
- *(graphql)* A list of ids is not the field that addresses one record ([f370683](https://github.com/salamaashoush/ferrimock/commit/f37068319564eed8dcbc505fef2f8a034617f357))
- *(fake-data)* A flag a template draws is not a fair coin either ([b304e89](https://github.com/salamaashoush/ferrimock/commit/b304e894fa0c147542dfa4a92df07e3bb2acd5d8))
- *(config)* A machine an editor cannot complete is a machine nobody writes ([ee9c5b1](https://github.com/salamaashoush/ferrimock/commit/ee9c5b11a90dd6e13ac851165d43d09a8050cfa9))
- *(cli)* A clap help string is rustdoc as well ([1cd464d](https://github.com/salamaashoush/ferrimock/commit/1cd464df9dfae1b1a5fffaaae20bb26a56ae89c9))
- Give the trait solver the depth the mock loader's future needs ([95a6e15](https://github.com/salamaashoush/ferrimock/commit/95a6e157c6413a1c57c34e05a59c8d434e197da1))

### Documentation

- *(doctor)* A public doc cannot link to a private constant ([855a70d](https://github.com/salamaashoush/ferrimock/commit/855a70d403db700b8df2ae24959ec926cdd4382d))
- *(proxy)* What it costs, measured against a direct baseline ([1540490](https://github.com/salamaashoush/ferrimock/commit/154049052c941dd79568d9477622630c4a440eed))

### Features

- *(fake-data)* A vocabulary deep enough to write with ([23d39f3](https://github.com/salamaashoush/ferrimock/commit/23d39f34f2acb83f8550f34d17c784cdc7b9a96c))
- *(doctor)* A lint reads the world it needs, not the one that is served ([7270a31](https://github.com/salamaashoush/ferrimock/commit/7270a31eb26d2f2f454634e07fe0ee209bb7a999))
- *(machine)* A machine is declared once and named, and its edges are the graph ([2ed9a5a](https://github.com/salamaashoush/ferrimock/commit/2ed9a5a86a782987a4aaeeb0b4316a20cf1883a6))
- *(machine)* An instance exists when something asks for it, and its edges are counted ([873fa3e](https://github.com/salamaashoush/ferrimock/commit/873fa3e80d78d759128bd67f26034d2fdcd95d24))
- *(machine)* Machines drive routes, with no schema anywhere ([199a892](https://github.com/salamaashoush/ferrimock/commit/199a89238dea4a4bfb6ad4710343a2114f9ccfde))
- *(machine)* A move can come from time, and an edge can come from anywhere ([868fbe7](https://github.com/salamaashoush/ferrimock/commit/868fbe74bffdbb3a015547502cc1a90179877865))
- *(doctor)* A branch nothing took is a coverage question, and a state nothing reaches is a defect ([348398c](https://github.com/salamaashoush/ferrimock/commit/348398cbbdf2724720939aac35be67ab3dbea54c))
- *(machine)* When, states and fire, lowered into the template they mean ([766b5f0](https://github.com/salamaashoush/ferrimock/commit/766b5f0b467e46149955580a898012e6cae7fde1))
- *(doctor)* The spec is an oracle, and consulting it found three real defects ([0a68ed4](https://github.com/salamaashoush/ferrimock/commit/0a68ed4a4126b4e046006f9c6766a7556707d65a))
- *(doctor)* Name the arrival pile, and give strict a way to be adopted ([6975a41](https://github.com/salamaashoush/ferrimock/commit/6975a412799b4be2ea8494a122529de256b2ae27))
- *(proxy)* A mock answers, or the real thing does, on one origin ([8a116ec](https://github.com/salamaashoush/ferrimock/commit/8a116ec71c1e0ce4271bd65279669ecb3b6a2f93))
- *(cli)* Ferrimock proxy, pointed at a dev server or a backend ([c4f6842](https://github.com/salamaashoush/ferrimock/commit/c4f6842511cc56c44cc0eae9bf2e3d6064372bb4))

### Refactoring

- *(machine)* States and the moves between them are not an entity's idea ([1d2e783](https://github.com/salamaashoush/ferrimock/commit/1d2e7833431d2e62199c41955491be13aad597b2))

### Testing

- The six ways this codebase failed quietly, each given something that watches ([0cf7cf0](https://github.com/salamaashoush/ferrimock/commit/0cf7cf0cb1f1018b99284ec276d543cabcf2ad7c))

## [0.3.0] - 2026-08-21

Nine breaking changes, all in the entity world and the spec-derived
backends. A world built from the same seed is not the world it was in
0.2.0 — different instance counts, different ids, different timestamps,
and optional fields that are now genuinely sometimes absent. See
[UPGRADING.md](UPGRADING.md) before upgrading.

### Bug Fixes

- *(lint)* Satisfy the clippy lints a newer nightly enforces ([7620c84](https://github.com/salamaashoush/ferrimock/commit/7620c84fee3086c785252b72cf7ad112f58780fc))
- *(template)* Keep structured responses through leading whitespace ([a8eaff7](https://github.com/salamaashoush/ferrimock/commit/a8eaff76733b5082710739b85424632d02411959))
- *(napi)* Surface the message a throwing handler actually threw ([1283220](https://github.com/salamaashoush/ferrimock/commit/1283220dd2ca9ccbb5382907988b3a7b5c4bc6c2))
- *(har)* Make a converted recording replay itself ([57aa883](https://github.com/salamaashoush/ferrimock/commit/57aa883e1ed71bc140a5620eda4c7dc6c2ba9e16))
- *(har)* Index the sequencing groups without panicking ([c353f81](https://github.com/salamaashoush/ferrimock/commit/c353f81462a6eba415da8564b3197a565d646145))
- *(lint)* Satisfy the checks CI runs but a local clippy does not ([9173549](https://github.com/salamaashoush/ferrimock/commit/9173549f93f344afa950afe791719098e95195dc))
- *(consolidation)* Answer with the id the URL asked for ([3ad593f](https://github.com/salamaashoush/ferrimock/commit/3ad593f086ad3d0048add0d4a80d64277cfe26b1))
- *(type-detector)* Keep an id the JSON kind it was recorded as ([b32c262](https://github.com/salamaashoush/ferrimock/commit/b32c26253f3b4915d57b601aca1b2a42c413e67e))
- *(consolidation)* Stop a partition outranking the template it split from ([c578662](https://github.com/salamaashoush/ferrimock/commit/c5786620997e02728fd2c87a95e105e4ea137946))
- *(codegen)* Answer a mixed listing with the kinds it recorded ([e4f7658](https://github.com/salamaashoush/ferrimock/commit/e4f7658b18ad2a89239acb27ff6ed371d5e57755))
- *(har)* Read a recording whose version the parser refuses to name ([7a8fccb](https://github.com/salamaashoush/ferrimock/commit/7a8fccbe321af29dd274e7a3d14d0e97f3dbfaaa))
- *(type-detector)* Read a value for what it is, and keep how it was written ([98802d0](https://github.com/salamaashoush/ferrimock/commit/98802d0bacb145fe9ea1abe7588e4d7c9ac454a8))
- *(type-detector)* Read a flag spelled both ways, and keep the spelling ([6d9a033](https://github.com/salamaashoush/ferrimock/commit/6d9a0333a8f069528dde17f4c46134975a0e2ce8))
- *(graphql)* Keep every type wrapper, and escape what goes into SDL ([7db3382](https://github.com/salamaashoush/ferrimock/commit/7db33823cd278c778ff374b740214fa50b881af6))
- *(lint)* Satisfy the spell check CI runs ([65d8fef](https://github.com/salamaashoush/ferrimock/commit/65d8fef7c656052e7cc8a357e1c43a0314eb1fda))
- *(test)* Gate the template entity tests on the feature that loads their schema ([aae3943](https://github.com/salamaashoush/ferrimock/commit/aae39437b789c41b6f080e1613d3f7cfd24fa2f9))
- *(world)* One relation, one mechanism, one answer ([95ed26b](https://github.com/salamaashoush/ferrimock/commit/95ed26ba90e248551936feb77caf85ef2a2dac83))
- *(world)* Hierarchies get roots, levels, and a cascade that reaches bottom ([385a5de](https://github.com/salamaashoush/ferrimock/commit/385a5deaa461ba0e187f008cce35f4be1757dc58))
- *(fake-data)* Draw a moment, not a year and a month and a day ([25d2477](https://github.com/salamaashoush/ferrimock/commit/25d2477da6711dbd0c06d8e3029916efbc895fc5))
- *(world)* A replacement replaces, and a token means what its field says ([dde3232](https://github.com/salamaashoush/ferrimock/commit/dde323298d83a872cbda8ede6fd9ec48f89fcf61))
- *(graphql)* A write whose key rides in an input object is still a write ([e6872da](https://github.com/salamaashoush/ferrimock/commit/e6872dafe968574d9e4559eb093dc6cf05987f18))
- *(rest)* Answer with the shape the document declared ([86f2284](https://github.com/salamaashoush/ferrimock/commit/86f228428c9f3551e5b4e29b99e35c638abc4dbc))
- *(lint)* Clear the two lints --all-features surfaces ([1a3081f](https://github.com/salamaashoush/ferrimock/commit/1a3081f09ccfe59f2488b3abf94d689747c6617d))
- *(features)* Fake-data needs the type detector it generates for ([f7bfd96](https://github.com/salamaashoush/ferrimock/commit/f7bfd9685d06f135b4328284bb7cf0ff739de4bc))
- *(deps)* Take h2 0.4.18 for RUSTSEC-2026-0258 ([5812e67](https://github.com/salamaashoush/ferrimock/commit/5812e6719e919f4acd08aaed4699a99b6ed4bddd))
- *(graphql)* A non-null lookup that misses says what is missing ([7417062](https://github.com/salamaashoush/ferrimock/commit/7417062244d32d69a3099f9747a438bc36ae0077))
- *(npm)* Resolve against the public registry, and pin it in the repo ([e277f30](https://github.com/salamaashoush/ferrimock/commit/e277f30013d5cc6e55d934fe88075fbda070abda))
- *(napi)* Hold @napi-rs/cli at 3.6, whose type generator still works ([75226c2](https://github.com/salamaashoush/ferrimock/commit/75226c273f3488f17fe7f5f55215d7bc97deac1f))

### Build

- Enable LTO and a single codegen unit for release ([5952fac](https://github.com/salamaashoush/ferrimock/commit/5952facb5c60e059524b75f643f058a8a0c256dc))
- *(napi)* Upgrade to napi 3.12.1 / napi-derive 3.6.3 ([b35492c](https://github.com/salamaashoush/ferrimock/commit/b35492c2c9a921f82aeca3cd404f3a59454ea669))

### Documentation

- OpenAPI-derived backends ([9728501](https://github.com/salamaashoush/ferrimock/commit/9728501f926b355425057a8479bb22d2a1570cff))
- Resolve three intra-doc links ([052a7a7](https://github.com/salamaashoush/ferrimock/commit/052a7a7b969563b545ef9629c23b513cbf16c080))
- *(graphql)* Point at the command that exists ([e06b554](https://github.com/salamaashoush/ferrimock/commit/e06b554026c3a4ddca7e85e865967f38515d5d6e))
- What to do about the nine breaking changes in 0.3.0 ([c3acf42](https://github.com/salamaashoush/ferrimock/commit/c3acf422c711b65a6301529b0e7d6870fb1ff444))

### Features

- *(fake-data)* Seed every generator for reproducible runs ([2929a99](https://github.com/salamaashoush/ferrimock/commit/2929a99ee4f638b95d22b59159fcc96f974a8f55))
- *(engine)* Explain why a request matched, or did not ([4cce68b](https://github.com/salamaashoush/ferrimock/commit/4cce68bfcebac66a609e70b17783aa8276b8393c))
- *(engine)* Count matches so tests can assert what ran ([94ce7b6](https://github.com/salamaashoush/ferrimock/commit/94ce7b68f5f9a42e21ee0d1234217d344615b593))
- *(config)* Declarative network_error ([60d3c34](https://github.com/salamaashoush/ferrimock/commit/60d3c346bbaba84b04ad16afe78b4f7af88361b8))
- *(engine)* Say what to widen when a request finds no mock ([7faa1a7](https://github.com/salamaashoush/ferrimock/commit/7faa1a7910bc464e38bf75a988f130a304afca9f))
- *(engine)* Rank near misses by shared path, not registration order ([0f59bb0](https://github.com/salamaashoush/ferrimock/commit/0f59bb03da4e3da8f80efdda45da17575fc4db45))
- *(config)* Retire a mock after one match with `once` ([07e847f](https://github.com/salamaashoush/ferrimock/commit/07e847f84905d5862ab3191ff026d80d76d7f3e8))
- *(consolidation)* Measure fidelity, and make the judgement calls pluggable ([6374e64](https://github.com/salamaashoush/ferrimock/commit/6374e64b2b300e3b48a80a075b2910131f74321e))
- *(ml)* Fit a network, and measure whether it was worth it ([d8ea8ae](https://github.com/salamaashoush/ferrimock/commit/d8ea8ae4ccd4ce065cecb4b62c582f71d5c973f2))
- *(fake-data)* Generate a value in the shape the field wrote it ([c219ded](https://github.com/salamaashoush/ferrimock/commit/c219dedc92cabb014d856482feb12e4cad5377a8))
- *(codegen)* Answer with the value the request carried, wherever it sits ([2ac32f9](https://github.com/salamaashoush/ferrimock/commit/2ac32f94e1d8b0069cb479f582ae704d4987c5e9))
- *(consolidation)* Detect request variance everywhere, and generalize a lone recording ([258682e](https://github.com/salamaashoush/ferrimock/commit/258682e8cb8250349352aa95b608fba60524fe30))
- *(cli)* A flag to generalize lone recordings, and leaf-level fidelity ([e7f344b](https://github.com/salamaashoush/ferrimock/commit/e7f344bd34c2cee7ef30178f7b6610d41b817908))
- *(ml)* An offline oracle for what the detector gets wrong ([d826892](https://github.com/salamaashoush/ferrimock/commit/d8268928747ec4485886b067060bfbc3e5173b8e))
- *(spec)* Compile a GraphQL schema into a stateful backend ([10ef003](https://github.com/salamaashoush/ferrimock/commit/10ef003adffe45472f0703391fbf9015aa19236a))
- *(cli)* Serve a spec as a backend, and say how much of it is real ([e0f6572](https://github.com/salamaashoush/ferrimock/commit/e0f657280e4f5d7eb17468a98286673e8a595e47))
- *(spec)* Read an OpenAPI document into the entity world ([5ab1e9c](https://github.com/salamaashoush/ferrimock/commit/5ab1e9c2b2efcd296675ac721e438f7e12ec1e6b))
- *(spec)* Serve an OpenAPI document as one mock per operation ([dd68c5b](https://github.com/salamaashoush/ferrimock/commit/dd68c5bdde85bde10619f0f227cbac6a074483a3))
- *(har)* Let a deployment name its own infrastructure headers ([7a70ece](https://github.com/salamaashoush/ferrimock/commit/7a70ece4a2cdb319fce6318b66cccc4e18cb22ff))
- *(world)* Field overrides, values worth reading, and one link per relation ([e74f8f9](https://github.com/salamaashoush/ferrimock/commit/e74f8f9bbcfe4d0da021f2b0dbbe9644c5cf422e))
- *(world)* A doctor that names the world's own tells ([8ded00f](https://github.com/salamaashoush/ferrimock/commit/8ded00f9efb95c8aed35aa80bdc32657c123bd29))
- *(world)* Size the world from the shape of the graph ([5ccf29d](https://github.com/salamaashoush/ferrimock/commit/5ccf29d80e7ae8de8bf32a03bab1b96deed6d2c0))
- *(world)* Split required from nullable, and let a field be missing ([18aec3c](https://github.com/salamaashoush/ferrimock/commit/18aec3ce310726c5f9ba63aeb459b18ab0502625))
- *(world)* Give every value a distribution instead of a flat line ([b775807](https://github.com/salamaashoush/ferrimock/commit/b7758076206c18052d00e92e0bb6cf5427f83226))
- *(world)* Scatter the census so a partition stops being visible ([79c93fb](https://github.com/salamaashoush/ferrimock/commit/79c93fbbdc87cfa167af4f68c0ff3ee0699855dc))
- *(world)* Let a record's fields agree with each other ([4146d6e](https://github.com/salamaashoush/ferrimock/commit/4146d6e00775afb08eaee3b98f34316856e7b8a0))
- *(world)* Give the world a history, and ids that agree with it ([cb01373](https://github.com/salamaashoush/ferrimock/commit/cb0137397f3efecb89a2de9f8566afa33e2054b8))
- *(spec)* Read the values a document wrote for a field ([502871c](https://github.com/salamaashoush/ferrimock/commit/502871c63e8aec8babf2f6d0ba3936c3551b1e52))
- *(world)* A status is a position in a lifecycle, not a draw from a set ([b6738fe](https://github.com/salamaashoush/ferrimock/commit/b6738feb3531d41dc7a413a32e5d836a527fe321))
- *(world)* Put every record somewhere ([be2f6d4](https://github.com/salamaashoush/ferrimock/commit/be2f6d40375a2840f928cea850bccfbf1e7d035d))
- *(world)* Give a many-to-many a tail on both sides ([2d9f7c1](https://github.com/salamaashoush/ferrimock/commit/2d9f7c1f8f48b81a704d986fc2bbf1cf8e1d8ea5))
- *(spec)* /me is whoever asked, not record zero ([9cc7139](https://github.com/salamaashoush/ferrimock/commit/9cc7139c1901f529e3ec4a4fd5fb622867e55857))
- *(spec)* Let a mount ask for the behaviour a document cannot describe ([4231ef2](https://github.com/salamaashoush/ferrimock/commit/4231ef23d54948046db88ab09fb090c4f1a1df1a))
- *(spec)* Fit a world's parameters to a recording ([67b2409](https://github.com/salamaashoush/ferrimock/commit/67b2409190ba0e79985371b733f7f3913587abf2))
- *(world)* Start empty, and keep what was written across a restart ([8290d9a](https://github.com/salamaashoush/ferrimock/commit/8290d9ac4011576ec280031c71de6a7c3a66a511))

### Miscellaneous

- Use neutral example endpoints in tests ([648e52d](https://github.com/salamaashoush/ferrimock/commit/648e52d6ab5ab08db7d908ab61a72ab27e08f112))
- *(bench)* Keep benchmark runs out of the repo ([99f09ce](https://github.com/salamaashoush/ferrimock/commit/99f09cef155aa0020bc2905369bb255df3eb3d74))
- Generalize the vendor-specific examples ([5695f05](https://github.com/salamaashoush/ferrimock/commit/5695f057d5a1fc15b36f3ac3acb4a31a175cdd94))
- Bring the npm manifests up to the workspace version ([f1f47cf](https://github.com/salamaashoush/ferrimock/commit/f1f47cf2060916b8e2786f0ef386b035bd7c4521))
- *(napi)* Regenerate the loader for the new version ([2f639b9](https://github.com/salamaashoush/ferrimock/commit/2f639b9e84786677962bdf04ae5eeaacaba9774b))

### Performance

- *(napi)* Resolve fall-through chains in Rust, not across NAPI ([cc70649](https://github.com/salamaashoush/ferrimock/commit/cc70649b922e958c6e49b3d2190f3aeabc516883))
- *(engine)* Match a recorded query without allocating per candidate ([cbf55c9](https://github.com/salamaashoush/ferrimock/commit/cbf55c9f5bdfbfe20ea934e25485198deea0823c))
- *(world)* Hash a stream name instead of building one ([00d557c](https://github.com/salamaashoush/ferrimock/commit/00d557cce1efe407824140046d62661f44b8cb94))
- *(world)* Settle a record's derived fields in one pass ([385daab](https://github.com/salamaashoush/ferrimock/commit/385daab860cb65f41cfb6aa1ef0b18d42f480b17))
- *(doctor)* Cap what a check walks by what it needs ([4448322](https://github.com/salamaashoush/ferrimock/commit/4448322ae052df00650f93c2f3158505835d9819))

### Refactoring

- *(napi)* Take filesystem paths as PathBuf, not String ([0b3e36b](https://github.com/salamaashoush/ferrimock/commit/0b3e36b0aaa1a3b15678ed73fced520995522b1f))
- *(engine)* Resolve a native handler in Rust, and stop it slowing matching ([b945b54](https://github.com/salamaashoush/ferrimock/commit/b945b5427c46db1c3f1b23eeb7c6c766471f3831))
- *(core)* Move the entity world into core and reach it from every lane ([225308f](https://github.com/salamaashoush/ferrimock/commit/225308f79957999de8c0b8b087ddb0dcd1af7f81))
- *(spec)* Move RootPlan to a protocol-neutral home ([302a787](https://github.com/salamaashoush/ferrimock/commit/302a7870fd424eeded10de0b5d46eeec05ab7d26))

### Testing

- *(bench)* Measure ferrimock against MSW fairly, and correct the claims ([acfa02d](https://github.com/salamaashoush/ferrimock/commit/acfa02d920d44296526b43d4782a7fc2a1d9a2f8))
- *(bench)* Replay a real recording corpus, and measure at that scale ([c834c23](https://github.com/salamaashoush/ferrimock/commit/c834c2363952dfc33ea37e7f3b27969c0f4bf886))
- Cover replay fidelity and the properties consolidation must hold ([41a0a28](https://github.com/salamaashoush/ferrimock/commit/41a0a28b0a72a2564019671fb047146134b21227))
- Stop two suites measuring the machine rather than the code ([200c63e](https://github.com/salamaashoush/ferrimock/commit/200c63e1297ffe764397ef1e62860541ffff7e9c))
- *(world)* Drive persistence through a restart, not a round trip ([1733f0a](https://github.com/salamaashoush/ferrimock/commit/1733f0ada05ddf8409e400ba31f29a7ced319a5c))

## [0.2.0] - 2026-08-07

### Features

- Upgrade to Tera 2, replace serde_yaml, decouple scripting from Tera ([555d81d](https://github.com/salamaashoush/ferrimock/commit/555d81de3533004b603eb75ecc170d5108f48932))

### Miscellaneous

- Release v0.2.0 ([b41ef00](https://github.com/salamaashoush/ferrimock/commit/b41ef008f3732c36f2bde421ba56ab91714410df))

### Performance

- *(template)* Give each cached template its own Tera instance ([0e3aadc](https://github.com/salamaashoush/ferrimock/commit/0e3aadce906df2d99e924eb379ccf644b3e0acd0))

## [0.1.7] - 2026-07-10

### Bug Fixes

- *(npm)* Pin workspace-internal dependencies to real versions ([a9ec78a](https://github.com/salamaashoush/ferrimock/commit/a9ec78a058c9351e4132ad0a956700e7391427a1))

