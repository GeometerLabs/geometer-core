# Geometer

Set limits for AI that acts in your business. You write down what the AI may do on its own, what needs a person's approval, and what is blocked. Then you test your AI agent against these rules before it goes live.

This package is the `geo` command. It runs on your computer. The demo and Studio need no account and no key.

## See it work

```sh
npx -y @geometer/cli demo
```

The demo tries five situations on a simulated system, for example a lost reply and a false instruction. It shows what goes ahead, what needs approval and what is blocked. It also saves the rules as a page that you can print.

The first example is software releases. Add `--pack secops` for security alerts, `payments` for refunds, `commerce` for shop prices or `markets` for trading orders.

## Draw your system in Geometer Studio

```sh
npx -y @geometer/cli studio
```

Studio opens in your browser with a complete example. You place the AI, its tools, its memory and the checks on a board, you write the rules, and you test the design. Studio runs on your computer only (`127.0.0.1`), and it saves your project in the folder where you start it.

## Write the rules with your coding assistant

In Claude Code:

```sh
claude mcp add geometer -- npx -y @geometer/cli mcp serve
```

In Cursor, VS Code and other tools that read `.mcp.json`:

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

Your assistant asks about the work, drafts the rules and checks them. The rules are one file, `geometer.charter.yaml`.

You can also do this in Claude or ChatGPT without an install. Add the MCP server `https://mcp.geometer.dev/mcp`.

## More commands

Install the command once with `npm install -g @geometer/cli`, or write `npx -y @geometer/cli` in place of `geo`.

| Command | What it does |
| --- | --- |
| `geo charter validate geometer.charter.yaml` | Checks the file with the rules |
| `geo report geometer.charter.yaml --out rules.html` | Puts the rules on one page, for the person who approves them |
| `geo explore ./my-agent` | Tests your agent with lost replies, repeated requests and false instructions. This needs Docker |
| `geo bench geometer.charter.yaml --model ollama:llama3.2` | Compares AI models on your rules. Add `--allow-hosted-model` for a model of a provider |
| `geo model providers` | Lists the model providers that you can connect |
| `geo verify-pack ./pack.json` | Checks a signed record offline |

The full guide is at [docs.geometer.dev](https://docs.geometer.dev/agents/quickstart/).

## Supported computers

npm installs only the program for your computer. On Windows, use WSL2.

| Computer | Package |
| --- | --- |
| Mac with Apple silicon | `@geometer/cli-darwin-arm64` |
| Mac with an Intel processor | `@geometer/cli-darwin-x64` |
| Linux on x86-64, and Windows with WSL2 | `@geometer/cli-linux-x64` |
| Linux on ARM64 | `@geometer/cli-linux-arm64` |

To use your own build, set `GEO_BINARY_PATH` to the `geo` program and `GEO_VERIFY_BINARY_PATH` to the `geo-verify` program.

## License

Apache-2.0. The source is at [GeometerLabs/geometer-core](https://github.com/GeometerLabs/geometer-core).
