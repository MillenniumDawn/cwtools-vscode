import { suite, test } from "vitest";
import * as assert from "assert";
import type { GraphLayoutTiming } from "../../src/common/graphTypes";
import {
	HostTimings,
	parseGraphLayoutTiming,
	profilingReport,
	type FileListTiming,
} from "../../src/host/hostTimings";

const created: FileListTiming = { files: 7400, outcome: "created", ms: 3.7126 };
const unchanged: FileListTiming = { files: 7400, outcome: "unchanged", ms: 0.5 };
const completed: GraphLayoutTiming = { nodes: 500, edges: 1200, outcome: "completed", ms: 812.3456 };
const superseded: GraphLayoutTiming = { nodes: 40, edges: 55, outcome: "superseded", ms: 12 };

suite("hostTimings", () => {
	test("the buffer keeps the newest records and drops the oldest", () => {
		const buffer = new HostTimings(3);
		for (let files = 1; files <= 5; files++) {
			buffer.record({ files, outcome: "refreshed", ms: files });
		}
		assert.deepStrictEqual(
			buffer.snapshot().map((t) => t.files),
			[3, 4, 5],
		);
	});

	test("a snapshot is a copy that later records do not change", () => {
		const buffer = new HostTimings(2);
		buffer.record(created);
		const before = buffer.snapshot();
		buffer.record(unchanged);
		assert.strictEqual(before.length, 1);
		assert.strictEqual(buffer.snapshot().length, 2);
	});

	test("no host records leaves the server log byte for byte", () => {
		assert.strictEqual(profilingReport("phase=parse 12ms\n", []), "phase=parse 12ms\n");
		assert.strictEqual(profilingReport("", []), "");
	});

	test("host records follow the server log under their own heading", () => {
		const report = profilingReport("phase=parse 12ms\nrss=31MB", [created, unchanged]);
		const lines = report.split("\n");
		assert.deepStrictEqual(lines.slice(0, 3), ["phase=parse 12ms", "rss=31MB", ""]);
		assert.match(lines[3] ?? "", /^=== Extension-host timings .*not the Rust server/);
		assert.match(report, /not UI paint/);
		assert.deepStrictEqual(lines.slice(-3), [
			"updateFileList outcome=created files=7400 ms=3.713",
			"updateFileList outcome=unchanged files=7400 ms=0.500",
			"",
		]);
	});

	test("an empty server log leaves only the host section", () => {
		const report = profilingReport("", [created]);
		assert.ok(report.startsWith("=== Extension-host timings"));
		assert.ok(report.endsWith("ms=3.713\n"));
	});

	test("the buffer keeps the newest graph records and drops the oldest", () => {
		const buffer = new HostTimings<GraphLayoutTiming>(2);
		buffer.record(completed);
		buffer.record(superseded);
		buffer.record({ ...completed, nodes: 3 });
		assert.deepStrictEqual(
			buffer.snapshot().map((t) => t.nodes),
			[40, 3],
		);
	});

	test("webview records get their own labeled section after the server log", () => {
		const report = profilingReport("phase=parse 12ms\n", [], [completed, superseded]);
		const lines = report.split("\n");
		assert.deepStrictEqual(lines.slice(0, 2), ["phase=parse 12ms", ""]);
		assert.match(lines[2] ?? "", /^=== Graph webview timings \(webview clock, not the Rust server or the extension host\)/);
		assert.match(report, /layout completion/);
		assert.match(report, /not first paint/);
		assert.ok(!report.includes("Extension-host timings"));
		assert.deepStrictEqual(lines.slice(-3), [
			"graphLayout outcome=completed nodes=500 edges=1200 ms=812.346",
			"graphLayout outcome=superseded nodes=40 edges=55 ms=12.000",
			"",
		]);
	});

	test("host and webview sections stay separate and the host section comes first", () => {
		const report = profilingReport("log", [created], [completed]);
		const hostAt = report.indexOf("=== Extension-host timings");
		const webviewAt = report.indexOf("=== Graph webview timings");
		assert.ok(hostAt > 0 && webviewAt > hostAt);
		assert.ok(report.slice(hostAt, webviewAt).endsWith("ms=3.713\n\n"));
		assert.ok(!report.slice(webviewAt).includes("updateFileList"));
		assert.ok(report.endsWith("ms=812.346\n"));
	});

	test("an empty server log leaves only the webview section", () => {
		const report = profilingReport("", [], [completed]);
		assert.ok(report.startsWith("=== Graph webview timings"));
	});

	test("no records at all leaves the server log byte for byte", () => {
		assert.strictEqual(profilingReport("phase=parse 12ms\n", [], []), "phase=parse 12ms\n");
		assert.strictEqual(profilingReport("", [], []), "");
	});
});

suite("parseGraphLayoutTiming", () => {
	const valid = { command: "graphLayoutTiming", nodes: 500, edges: 0, outcome: "timeout", ms: 60_000.5 };

	test("keeps only the known fields of a valid message", () => {
		assert.deepStrictEqual(parseGraphLayoutTiming({ ...valid, extra: "x" }), {
			nodes: 500,
			edges: 0,
			outcome: "timeout",
			ms: 60_000.5,
		});
	});

	test.each(["completed", "superseded", "timeout", "failed"])("accepts the %s outcome", (outcome) => {
		assert.strictEqual(parseGraphLayoutTiming({ ...valid, outcome })?.outcome, outcome);
	});

	test.each([
		["not an object", 42],
		["null", null],
		["a string", "completed"],
		["an unknown outcome", { ...valid, outcome: "done" }],
		["an outcome that forges a section", { ...valid, outcome: "completed\n=== Extension-host timings ===" }],
		["an inherited outcome name", { ...valid, outcome: "toString" }],
		["a missing outcome", { ...valid, outcome: undefined }],
		["a non-string outcome", { ...valid, outcome: 1 }],
		["a negative node count", { ...valid, nodes: -1 }],
		["a fractional edge count", { ...valid, edges: 1.5 }],
		["an unsafe node count", { ...valid, nodes: Number.MAX_SAFE_INTEGER + 1 }],
		["a string node count", { ...valid, nodes: "3" }],
		["a missing edge count", { ...valid, edges: undefined }],
		["a negative duration", { ...valid, ms: -0.1 }],
		["an infinite duration", { ...valid, ms: Infinity }],
		["a NaN duration", { ...valid, ms: NaN }],
		["a string duration", { ...valid, ms: "5" }],
	])("rejects %s", (_name, message) => {
		assert.strictEqual(parseGraphLayoutTiming(message), undefined);
	});
});
