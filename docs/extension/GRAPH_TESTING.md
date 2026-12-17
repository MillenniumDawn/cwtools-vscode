# Graph webview regression tests

Run `npx --no-install vitest run extension/test/unit/graphLayout.test.ts` for the
headless graph suite, or `npm run test:node:coverage` for the full node report.

The suite runs on the headless Cytoscape harness in
`extension/test/unit/support/graphHeadless.ts`.
[Graph layout partition performance](GRAPH_LAYOUT_PERFORMANCE.md) describes that
harness and covers the isolated/connected partition. Here the real canvas.ts
extension also runs, against a small DOM/canvas boundary stub.

The suite covers asynchronous layout ordering, stalled-layout reporting and
replacement cleanup, the closed neighborhood hover classes, bounded class-update
work, drawExtra label caching and shadow limits, canvas pixel ratios/resize/
transforms, lazy tooltip creation, detail expansion, simple/expanded mouseout
behavior, graph-replacement cleanup and edge building. Import validation is in
`graphImportMetadata.test.ts` on the same harness. Rejected image merges and
FileReader export errors are in `graphExport.test.ts` on that harness. Import
failures and successful image export run against the real webview in the `host`
label (`extension/test/host/extension.test.ts`).

Hover dims every element outside the hovered neighborhood through opacity
mappers that read one module variable, so only the neighborhood carries a
class. `graphHoverPerf.bench.ts` times enter, move and leave on a 5,000 node
graph against a copy of the old class-based handlers, alternating the two:
`npm run bench:node -- extension/test/unit/graphHoverPerf.bench.ts --silent=false`.

With Millennium Dawn next to this checkout or at `CWTOOLS_CORPUS`, the same
command also measures hover on the USA focus tree's prerequisite links. It runs
ELK separately on that graph with fixed node sizes, alternating bundled ELK and
a fresh worker thread. `layoutMs` includes startup. `maxTickGapMs` is the longest
gap in a 5 ms timer during each layout. Neither measures browser frame time.
The host suite checks the exported positions after layout in a real webview.
Use the same deterministic inputs and procedure on both revisions for any
performance claim; keep operation counts separate from elapsed timings.
