# Polarion-rs internals

How the crates fit together and how a call travels through them, for people changing the code. Installing and using
the tools is covered by the [README](../README.md).

```mermaid
flowchart LR
    cli["polarion-cli<br/>the polarion binary"] --> commands["polarion-commands"]
    cli -- "polarion mcp" --> mcp["polarion-mcp"]
    mcp --> commands
    cli -- "polarion script" --> script["polarion-script"]
    mcp -- "polarion_script" --> script
    script --> commands
    commands --> lib["polarion"]
    lib --> soap["polarion-soap"]
    lib -- "feature markdown" --> md["polarion-markdown"]
    soap --> server[("Polarion")]
```

| Page | What it covers |
|---|---|
| [Architecture](architecture.md) | The crate layers, why SOAP is the backbone, where each concern lives, one call from end to end |
| [SOAP client](soap-client.md) | `polarion-soap` at run time: envelopes, the shared session and its renewal, the read-only allowlist, the write filter, untyped values, errors |
| [Library](library.md) | `polarion`: area handles, domain types and conversions, the write guard and restricted mode, the coverage contract |
| [Markdown](markdown.md) | `polarion-markdown` and descriptions as Markdown: both conversions, mermaid diagrams as SVG attachments, diagrams of other languages and the programs that render them, the request sequences, security |
| [Commands](commands.md) | `polarion-commands` and its macros: command DTOs, the generated catalog, JSON arguments, output schemas |
| [Front ends](front-ends.md) | The `polarion` CLI and its MCP server (`polarion mcp`, crate `polarion-mcp`): dispatch, tool selection, attachments, HTTP |
| [Scripts](scripting.md) | `polarion-script`: Python scripts in Monty, the worker process, its protocol and limits, `polarion script` and `polarion_script` |
| [Code generation](code-generation.md) | `xtask`: the SOAP client from the WSDLs |
| [Testing](testing.md) | Test layers, the coverage chain, the live suite and its safety gate |
| [Releasing](releasing.md) | The release workflow: semver tags, binaries for each platform, publishing to crates.io |

Read [Architecture](architecture.md) first; the other pages go one layer deeper each and can be read on their own.
The diagrams name real functions, types and files. When you change one of them, update the page that shows it.
