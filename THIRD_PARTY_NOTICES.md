# Third-Party Notices

## VSCode Codicons

- Project: https://github.com/microsoft/vscode-codicons
- Package: @vscode/codicons version 0.0.46-24
- Vendored files: vendor/codicons/codicon.ttf, codicon.css, LICENSE, LICENSE-CODE
- Icon artwork/font: Creative Commons Attribution 4.0 International (CC-BY-4.0), Copyright (c) Microsoft Corporation.
- CSS/code: MIT License, Copyright (c) Microsoft Corporation.
- Generated mapping: crates/rc-ui-egui/src/codicons.rs is derived from vendored codicon.css.

The Codicons font is embedded into the RustCode binary so toolbar, explorer, tabs,
status bar, completion items and window controls use the same icon language as VSCode.


## Visual Studio Code language configuration references

- Project: https://github.com/microsoft/vscode
- Reference commit: `5752945b2d8eb4caadb1b01aa3dfd02858643701`
- Adapted sources: bundled `extensions/*/language-configuration.json` files (Rust, JavaScript, TypeScript, JSON, CSS, HTML, C/C++, Go, Java, Python, Shell, YAML, Markdown, XML), with semantics checked against `src/vs/editor/common/languages/languageConfigurationRegistry.ts` and `supports/{onEnter,characterPair}.ts`.
- Adaptation: patterns and language metadata are re-encoded as Rust-validated built-in tables in `crates/rc-ext/src/builtin_languages.rs`; JavaScript-only lookaround/backreference expressions are simplified or omitted to keep the safe Rust `regex` subset.
- License: MIT License, Copyright (c) Microsoft Corporation.

The MIT License text for this reference material is the same permissive license reproduced below:

```text
MIT License

Copyright (c) Microsoft Corporation.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
