import {build} from "esbuild";
import {readFileSync, writeFileSync} from "node:fs";
const result = await build({
  entryPoints:["main.mjs"], bundle:true, platform:"node", target:"node22",
  format:"cjs", outfile:"build/worker.cjs", metafile:true, minify:true, legalComments:"inline"
});
const included = Object.entries(result.metafile.outputs["build/worker.cjs"].inputs)
  .filter(([name,{bytesInOutput}])=>name.startsWith("node_modules/") && bytesInOutput);
const licenses = ["@earendil-works/pi-agent-core, pi-ai, pi-schema\n",readFileSync("LICENSE-pi","utf8"),
  readFileSync("node_modules/@earendil-works/pi-schema/THIRD_PARTY_NOTICES/typebox-LICENSE","utf8")];
for (const pkg of new Set(included.map(([name])=>name.match(/^node_modules\/((?:@[^/]+\/)?[^/]+)/)[1]))) {
  if (pkg.startsWith("@earendil-works/pi-")) continue;
  licenses.push(pkg,readFileSync("node_modules/"+pkg+"/LICENSE","utf8"));
}
writeFileSync("build/NOTICE.txt",licenses.join("\n"));
