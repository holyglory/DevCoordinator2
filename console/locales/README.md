# Console message catalogs

`manifest.json` owns the locale registry and maps each namespace to **an array
of files**. A namespace can be split into smaller files without changing message
IDs or page code. English is the source locale. Source IDs are stable: changing
copy does not require renaming its ID.

The `auth` namespace uses `auth-messages.json`, not the credential-store name
`auth.json`. Producers must follow the manifest's explicit paths rather than
derive filenames from namespace IDs; cleanup keeps credential names protected.

A file is a UTF-8 JSON object mapping IDs to plain-text messages. Parameters use
`{name}`. Plurals use `{ "argument": "count", "forms": { "one": "…", "other": "…" } }`;
include every category returned by `Intl.PluralRules` for that locale. Exact
numeric forms such as `=0` are supported. Translations contain no HTML. DOM
insertion and attribute escaping belong to the renderer.

Product templates mark their own text with `data-i18n="namespace.id"` and JSON
`data-i18n-args`; attributes use `data-i18n-attrs`. Dynamic code can use the shared
runtime's `text` and `markup` bindings. Language changes update those explicit
bindings in place. Never translate by matching arbitrary DOM text: tasks, user
names, comments, log output and artifact content are not application messages.

Shared namespaces load first. Feature fragments load on demand. Keep messages
used by more than one page in a shared namespace. For example, Progress and
Usage must both be able to describe saved measurements on a direct visit.
The browser assembles each source and translated namespace atomically.
It can retry failed downloads and uses English for missing messages.
The picker distinguishes both Chinese
scripts and both scripts for Serbian and Montenegrin. Its short label uses
the registered language code even when a formatting service treats it as an
alias of another language. Browser preferences determine which enabled
language the Console tries first. The catalog determines availability.

To add a language, add its canonical tag, English/native names, direction,
one to three representative speaking countries, and namespace file arrays.
Country flags are supplementary and do not identify a language. Use licensed
local flag assets. Begin with `status: "draft"`. Translate all required fragments
and run `node scripts/locales/validate.mjs --locale TAG` for that locale, then
`node scripts/locales/validate.mjs --all` for complete rollout admission.
Ordinary validation checks enabled locales and explicitly reports drafts.
An optional `intlFallbacks` array declares formatting and sorting fallbacks for
languages missing from an Intl service. The selected language is tried first
and English last; the browser or server default never decides the fallback.
Romansh explicitly falls back to English collation where native collation is
unavailable. Missing English-fallback messages keep English plural grammar.
Linguistic review is separate from key parity; copying English into a locale is
not a completed translation. Keep the locale draft until review is complete.
Run `node scripts/locales/audit-content.mjs --locale TAG` for longer English
matches and `node scripts/locales/audit-equality.mjs --locale TAG` for all
exact matches, including short labels. Each translated plural branch is
compared with every English form, including when a language has more forms
than English. The report names the matching branch in the translation.

Run `node scripts/locales/audit-contamination.mjs --locale TAG --strict`
to check for known translation prefixes, mixed scripts, malformed words with
English endings, untranslated phrases and fragments copied from another
language. The checks cover specific errors
seen in these catalogs and can miss other mistakes. Omit `--locale TAG` to
review all languages. Review every finding in context, including shared words,
brand names and technical identifiers. Record justified matches with the
review and rewrite any mixed-language sentence. Read every namespace and
plural branch, then run the translated browser journey in both themes as
described in [Console verification](../../docs/console.md).

The first rollout covers nationally official/co-official written languages in
the agreed Council of Europe scope, plus Russian and four East Asian entries.
The registry includes both Norwegian written standards, both Serbian and
Montenegrin scripts, and the two Chinese scripts. It is extensible; regional and
minority languages outside that initial boundary can be added through the same
workflow. English, Chinese scripts and country flags do not follow one-to-one
country/language assumptions.
