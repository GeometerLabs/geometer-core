# Geometer user documentation

These pages are Geometer's public documentation (https://geometer.dev/docs). They live here, beside the code, so a
change to a screen, a command or a step changes its explanation in the same commit, and each release ships docs that
match it. Internal documents (Explanation, ADRs, Deferred, plans) stay in `docs/` and are never published.

## Publishing

```sh
node tools/docs/build_docs.mjs --out <public-web>/src/data/docs.json
```

Then, in public-web, `npm run build`: its content checks validate every page (known block types, unique ids, every
internal link resolving, no raw HTML, no "safe", "proves", "guarantee" or percentages, no internal labels). Publish the
docs with the release they describe.

## Files

- `order.json`: the pages in reading order (slugs). `groups.json`: the sidebar groups.
- `<slug>.md`: one page.

## Syntax (restricted Markdown; nothing else is recognised)

Front matter between `---` lines: `slug`, `title`, `group` (an id from groups.json), `description` (search and link
previews), `lede` (the opening sentence under the title).

| Write | For |
| --- | --- |
| `## id \| Heading` / `### id \| Heading` | a heading with a stable anchor id |
| a plain paragraph | a paragraph; `` `code` ``, `**bold**` and `[text](/docs/page#id)` links inside |
| `- item` | a list |
| `1. step` | numbered steps |
| ```` ```label ```` … ```` ``` ```` | a code block with a label such as `sh` |
| a code block holding only `include: snippets/file` | a code block with that file's text (under `docs/user/`), so a snippet the product prints has one source |
| `> note Title: text` / `> warning Title: text` | a callout |
| `Table: caption` then pipe rows (first row is the header) | a table |
| `=> /docs/page \| Text \| note` | a list of links |
| `Term :: text` (optionally `Term {#id} :: text`) | a definition list |
| `{{plan.basic.fee}}`, `{{date}}` | a number from Geometer's price list, by its id (the agents repository's `prices/*.json`), or the list's own day. The export keeps it; the site fills it from the list it pulled, as it writes prices everywhere else, and its build fails on an id the list does not have. Never in a title or description |

**Prices are never typed.** A price, allowance or limit that is in the price list is written as its placeholder, never as a number, so the docs cannot fall behind a new list. A worked example says the sum (`2 x {{plan.business.fee}} + 1 x {{plan.basic.fee}}`) rather than its total. A demo shop's own amounts (Glow Salon's ₹450 haircut, its ₹200 deposit) are not list prices and stay as they are; the site's price test allows them only in the places it names.

Write for someone using Geometer for the first time: what each step does and what they will see, buttons named as
the app names them, limits stated plainly. Never say "safe" or "proves", and use counts, not percentages.
