# Use typed translation catalogs instead of an i18n library

## Status

Accepted.

## Decision

Desktop text lives in one TypeScript catalog per **Display Language**. English is the source catalog, and every other catalog must satisfy its shape. Error messages are typed against the generated error codes from [ADR 0023](0023-render-error-text-from-generated-codes.md). A small lookup function fills `{name}` placeholders, and the few English plural cases use `Intl.PluralRules`.

Tests enforce the following:

- every catalog has the same keys as English;
- every message has the same placeholders as its English source;
- only a capped share of values is identical to English, with an allowlist for terms kept in English such as **Bot**;
- no catalog reuses an English object.

Whoever changes English text updates every catalog in the same pull request.

This setup covers four locales with trivial plural rules. Plain TypeScript gives compile-time completeness and parameter checks against generated Rust types, which we verified with the repository's TypeScript version. Metheus needs none of the runtime features of a library: lazy loading backends, language detection, or namespaces.

## Considered Options

- **i18next with react-i18next**: Paseo and Orca use it. Neither type-checks keys at compile time, and it adds runtime features that Metheus would not use.
- **FormatJS or Lingui**: these use ICU messages and extraction tooling aimed at external translation platforms. Metheus translates in the same pull request instead.
- **General Translation**: T3 Code uses it. It is prerelease, and because its keys are hashes of the English text, editing English discards existing translations.

## Consequences

- Adding a locale with complex plural or gender rules means revisiting ICU MessageFormat.
- Terminology, style rules, and the translation workflow live in the project's i18n guide, which agents read before translating.
