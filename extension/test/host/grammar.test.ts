import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import * as vscode from "vscode";

interface SyntaxToken {
	c: string;
	t: string;
}

suite("packaged TextMate grammars", function () {
	this.timeout(60000);

	async function capture(name: string, lines: string[]): Promise<SyntaxToken[]> {
		const dir = await fs.mkdtempDisposable(path.join(os.tmpdir(), "cwtools-grammar-"));
		try {
			const file = path.join(dir.path, name);
			await fs.writeFile(file, lines.join("\r\n"));
			return await vscode.commands.executeCommand<SyntaxToken[]>(
				"_workbench.captureSyntaxTokens", vscode.Uri.file(file),
			);
		} finally {
			await dir.remove();
		}
	}

	function selected(tokens: SyntaxToken[], texts: string[]) {
		return tokens.filter(({ c }) => texts.includes(c.trim())).map(({ c, t }) => [c.trim(), t]);
	}

	test("script block nesting survives line breaks", async () => {
		const tokens = await capture("block.gui", ["namespace = demo", "outer = {", "}"]);
		assert.deepEqual(selected(tokens, ["namespace", "demo", "{", "}"]), [
			["namespace", "source.mod meta.namespace.paradox meta.namespace.identifier.txt keyword.other.namespace.txt"],
			["demo", "source.mod meta.namespace.paradox meta.namespace.identifier.txt entity.name.type.namespace.txt"],
			["{", "source.mod meta.block.paradox punctuation.section.block.begin.paradox"],
			["}", "source.mod meta.block.paradox punctuation.section.block.end.paradox"],
		]);
	});

	test("CWT directives and subsequent declarations use distinct scopes", async () => {
		const tokens = await capture("rule.cwt", ["## cardinality = 0..1", "type[thing] = bool"]);
		assert.deepEqual(selected(tokens, ["cardinality", "type", "thing", "bool"]), [
			["cardinality", "source.cwt comment.line.directive.cwt keyword.control.directive.cwt"],
			["type", "source.cwt meta.construct.cwt keyword.declaration.construct.cwt"],
			["thing", "source.cwt meta.construct.cwt entity.name.tag.construct.cwt"],
			["bool", "source.cwt support.type.primitive.cwt"],
		]);
	});

	test("an unclosed localization value does not swallow the next key", async () => {
		// The capture command selects by basename, so the fixture associates this filename.
		const tokens = await capture("test_l_english.yml", [
			"l_english:", ' FIRST:0 "世界', ' NEXT:0 "$OTHER$"',
		]);
		assert.deepEqual(selected(tokens, ["FIRST", "世界", "NEXT", "$OTHER$"]), [
			["FIRST", "source.paradox-localisation entity.name.tag.paradox"],
			["世界", "source.paradox-localisation string.quoted.double.paradox"],
			["NEXT", "source.paradox-localisation entity.name.tag.paradox"],
			["$OTHER$", "source.paradox-localisation string.quoted.double.paradox variable.parameter.paradox"],
		]);
	});
});
