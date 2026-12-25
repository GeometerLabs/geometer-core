# `@geometer/cli`

Zero-setup npm package for the **Geometer CLI (`geo`)** and standalone **offline receipt verifier (`geo-verify`)** — no `curl | sh`, no Rust compiler, and no manual `PATH` edits.

Under the hood, npm automatically installs only the precompiled native Rust binary for your OS and CPU (`darwin-arm64`, `darwin-x64`, `linux-x64`, or `linux-arm64`).

## 1-Line Builder Setup (Local MCP Charter Wizard)

Connect Geometer directly inside **Claude Code**, **Cursor**, or **VS Code** with zero prerequisite binary install:

### Claude Code

```sh
claude mcp add geometer -- npx -y @geometer/cli mcp serve
```

### `.mcp.json` (Cursor / VS Code / Claude Code)

```json
{
  "mcpServers": {
    "geometer": {
      "command": "npx",
      "args": ["-y", "@geometer/cli", "mcp", "serve"]
    }
  }
}
```

Or install globally once:

```sh
npm install -g @geometer/cli
geo --help
```

## Common Builder Commands

```sh
# 1. Run the zero-key 20-second local demo (Software Factory, SecOps, or Refunds)
npx -y @geometer/cli demo --pack devfactory

# 2. Open Geometer Studio: draw a system that uses AI, see its rules and limits, and test the design
npx -y @geometer/cli studio

# 3. Start the local Charter-first MCP server (draft, validate, write geometer.charter.yaml)
npx -y @geometer/cli mcp serve

# 4. Benchmark open & proprietary models against your Charter (auto-recorded to Studio)
npx -y @geometer/cli bench geometer.yaml --model openrouter:meta-llama/llama-3.3-70b-instruct --allow-hosted-model

# 5. Inspect plugged-in model providers & recorded performance stats
npx -y @geometer/cli model providers
npx -y @geometer/cli model stats

# 6. Verify a signed Guard receipt pack offline (zero network calls)
npx -y @geometer/cli verify-pack --help
```

## Supported Platforms

| Platform | Package |
| --- | --- |
| macOS (Apple Silicon) | `@geometer/cli-darwin-arm64` |
| macOS (Intel) | `@geometer/cli-darwin-x64` |
| Linux (`x86_64`, including Windows WSL2) | `@geometer/cli-linux-x64` |
| Linux (`arm64` / AWS Graviton) | `@geometer/cli-linux-arm64` |

Don't need local CLI execution? Draft and validate a `geometer.charter/1` file directly in Claude.ai or ChatGPT with zero install via our stateless Streamable HTTP MCP endpoint: `https://mcp.geometer.dev/mcp`.

## Environment Overrides (Air-Gapped / Custom Builds)

- `GEO_BINARY_PATH` — path to a locally compiled `geo` binary
- `GEO_VERIFY_BINARY_PATH` — path to a locally compiled `geo-verify` binary

## License

Apache-2.0 — see [GeometerLabs/geometer-core](https://github.com/GeometerLabs/geometer-core).
