import { expect, test } from "bun:test";

test("the GitHub bug form asks for a description and pasted diagnostics and applies triage labels", async () => {
  const template = Bun.file(new URL("../../../.github/ISSUE_TEMPLATE/bug_report.yml", import.meta.url));
  const form = Bun.YAML.parse(await template.text());

  expect(form).toMatchObject({
    name: "Bug report",
    description: expect.any(String),
    labels: ["needs-triage", "bug"],
    body: [
      { type: "textarea", id: "what-happened", attributes: { label: "What happened?" }, validations: { required: true } },
      { type: "textarea", id: "steps-to-reproduce", attributes: { label: "Steps to reproduce" } },
      { type: "textarea", id: "expected-behavior", attributes: { label: "Expected behavior" } },
      {
        type: "textarea", id: "diagnostics",
        attributes: { label: "Diagnostics", render: "text", description: expect.stringMatching(/paste the Diagnostics Report/i) },
      },
    ],
  });
});
