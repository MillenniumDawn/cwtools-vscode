import { suite, test } from "vitest";
import * as assert from "assert";
import * as fs from "fs";
import * as path from "path";

const manifest = JSON.parse(
	fs.readFileSync(
		path.resolve(__dirname, "../../package/package.json"),
		"utf8",
	),
) as {
	contributes: {
		configuration: Array<{
			properties: Record<
				string,
				{ scope?: string; type?: string; default?: unknown }
			>;
		}>;
		configurationDefaults: Record<string, unknown>;
		languages: Array<{ id: string }>;
	};
};

function configurationProperty(
	setting: string,
): { scope?: string; type?: string; default?: unknown } | undefined {
	for (const contribution of manifest.contributes.configuration) {
		const property = contribution.properties[setting];
		if (property) return property;
	}
	return undefined;
}

function configurationScope(setting: string): string | undefined {
	return configurationProperty(setting)?.scope;
}

suite("manifest — configuration scopes", () => {
	test("rules_folder is application-scoped and cannot be set per workspace", () => {
		assert.strictEqual(
			configurationScope("cwtools.rules_folder"),
			"application",
		);
	});

	test("enable is a window-scoped boolean enabled by default", () => {
		assert.deepStrictEqual(configurationProperty("cwtools.enable"), {
			scope: "window",
			type: "boolean",
			default: true,
			description: "%configuration.cwtools.enable.description%",
		});
	});

	test("automatic rules reload is enabled by default", () => {
		assert.deepStrictEqual(configurationProperty("cwtools.rules.autoReload"), {
			scope: "window",
			type: "boolean",
			default: true,
			description: "%configuration.cwtools.rules.autoReload.description%",
		});
	});
});

suite("manifest — configuration defaults", () => {
	// They hold in every project, also where the extension does not start.
	test("only the extension's own languages get other defaults", () => {
		const own = manifest.contributes.languages.map(({ id }) => `[${id}]`);
		const others = Object.keys(manifest.contributes.configurationDefaults).filter(
			(key) => !own.includes(key),
		);
		assert.deepStrictEqual(others, []);
	});
});
