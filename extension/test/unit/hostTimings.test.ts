import { suite, test } from "vitest";
import * as assert from "assert";
import {
	HostTimings,
	profilingReport,
	type FileListTiming,
} from "../../src/host/hostTimings";

const created: FileListTiming = { files: 7400, outcome: "created", ms: 3.7126 };
const unchanged: FileListTiming = { files: 7400, outcome: "unchanged", ms: 0.5 };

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
});
