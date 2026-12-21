import { test } from "node:test";
import assert from "node:assert/strict";
test("passes", () => assert.equal(1 + 1, 2));
test("fails with a real assertion", () => assert.equal(0.1 + 0.2, 0.3));
