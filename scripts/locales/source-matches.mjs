// A target language can have more plural categories than the source.
// Compare each translated form with every source form, keeping the target
// category in the report so reviewers can find the untranslated branch.
export function sourceMatches(source, target) {
  if (typeof source === 'string') {
    return source === target ? [{ form: null, value: target }] : [];
  }
  const originals = new Set(Object.values(source?.forms ?? {}));
  return Object.entries(target?.forms ?? {})
    .filter(([, value]) => typeof value === 'string' && originals.has(value))
    .map(([form, value]) => ({ form, value }));
}
