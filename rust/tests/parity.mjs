import { loadCatalog, searchCatalog } from "../../dist/local/catalog.js";
import { strict as assert } from "node:assert";
import { execFileSync } from "node:child_process";
const catalog = await loadCatalog("../data/jobs.json.gz");
for (const [q, city, offset, capability] of [
  ["", "", 0, "actionable"], ["Rust", "", 0, "all"], ["开发", "上海", 11, "assisted"],
  ["", "", 30, "auto"], ["产品 经理", "", 2, "unavailable"], ["", "", 0, "unverified"]
]) {
  const expected = searchCatalog(catalog, q, city, offset, 3, capability);
  const result = execFileSync("./target/release/aioffer", ["jobs",q,"--city",city,"--offset",String(offset),"--limit","3","--capability",capability,"--json"]);
  assert.deepEqual(JSON.parse(result),expected);
  console.log("与上游一致", q, city, capability, offset, expected.total);
}
