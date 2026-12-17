// Find likely mixed-language product messages. This is a review aid, not a
// language classifier: brand names, identifiers and user-authored data stay out
// of the catalogs and are not examined here.
import fs from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
const root=fileURLToPath(new URL('../../',import.meta.url));
const localeRoot=path.join(root,'console/locales');
const stopWords=['the','and','or','why','needs','you','your','could','not','load','loading','available','unavailable','response','history','is','are','to','view','show','open','remove','critical','dismissed','incident','reported','health','system','trends','host','capacity','search','find','details','logs','next','step','active','dismiss','restore','managed','storage','memory','free','average','scale','this','that','with','for','from','of','in','on','by','before','after','still','here','finish','action','already','recorded','complete','current','previous','matching','period','plan','task','repository','resources','review','refresh','try','again'];
const phrasePatterns=[/your comment and marks are still here/i,/to attach this comment/i,/the text label before saving/i,/wait for it to finish/i,/could not be confirmed/i,/is available/i,/is unavailable/i,/needs attention/i,/the stored incident/i,/open plan task/i,/view delivery evidence/i,/loading screenshot/i,/no .* available/i,/this project uses shared/i,/interactive plan timeline/i,/showing .* of .* open tasks/i];
// Keep accented Latin words together. Splitting Šis or mēģināt at
// non-ASCII letters would count "is" or "in" as English words.
const tokenRe=/\p{Script=Latin}[\p{Script=Latin}\p{M}'-]*/gu;
// Check the alphabet independently of key parity and agreement between the
// page and its catalog. Preserve product names, login instructions, standard
// units and examples such as language tags. Do not ignore arbitrary capitals.
const cyrillic = new Set(['bg', 'cnr-Cyrl', 'mk', 'ru', 'sr-Cyrl', 'uk']);
const technical = new Set([
  'API', 'CPU', 'DNS', 'ID', 'MiB', 'QA', 'SHA-256', 'TTL', 'USD', 'UTC', 'p95',
  'Codex', 'Compose', 'DevCoordinator', 'Docker', 'Git', 'Google', 'Telegram',
  'GOOGLE_CLIENT_ID', 'GOOGLE_CLIENT_SECRET', 'OAuth', 'URI', 'cookie', 'env',
  'en', 'ru', 'pt-BR', 'my-app', 'moja-aplikacija',
]);
function scriptMismatch(locale, value) {
  const latin = locale === 'cnr-Latn' || locale === 'sr-Latn';
  if (!latin && !cyrillic.has(locale)) return null;
  const label = value.replace(/\{[a-zA-Z0-9_]+\}/g, '');
  if (/\p{Script=Latin}\p{Script=Cyrillic}|\p{Script=Cyrillic}\p{Script=Latin}/u.test(label)) {
    return 'mixed-alphabet-word';
  }
  if (latin) return /\p{Script=Cyrillic}/u.test(label) ? 'unexpected-script' : null;
  const prose = label.replace(/Google Cloud Console|APIs & Services|Credentials|Web application|client ID|\/start/g, ' ');
  const words = prose.match(/[\p{Script=Latin}0-9_]+(?:-[\p{Script=Latin}0-9_]+)*/gu) || [];
  return words.some(word => /\p{Script=Latin}/u.test(word) && !technical.has(word)) ? 'unexpected-script' : null;
}
const draftPrefix = /^(?:Aistriúchán Gaeilge|Lëtzebuergesch|Traduzzjoni Maltija|Traducere română|Македонски превод|Slovenčina|Slovenščina|Rumantsch):\s+/u;
// Previously translated stems acquired the English plural or past tense
// suffix. Constrain this check to confirmed forms and whole words: other
// languages legitimately use -ed, -s and compound nouns.
const malformedInflections = {
  da: /^(?:implementerings|afvised)$/iu,
  de: /^ablehnened$/iu,
  es: /^(?:componenteees?|señal comunicadas|ocultared)$/iu,
  fr: /^revueed$/iu,
  it: /^nascondied$/iu,
  nl: /^(?:afwijzened|taaks|gemeld signaals|verbergened)$/iu,
  pl: /(?<!\p{L})(?:wdrożenies|sygnałs|ukryjed|przegląded)(?!\p{L})/iu,
  pt: /^(?:implementaçãos|ocultared)$/iu,
};
export function contaminationReason(locale, namespace, id, value, source) {
  if (Object.hasOwn(malformedInflections, locale) && malformedInflections[locale].test(value)) return 'malformed-inflection';
  // Regression guards for observed donor-template copying. These do not claim
  // general language detection; names, cognates and reviewed loans remain valid.
  if (draftPrefix.test(value)) {
    const body = value.replace(draftPrefix, '');
    const originals = typeof source === 'string' ? [source] : Object.values(source?.forms || {});
    if (originals.includes(body)) return 'prefixed-source';
  }
  if (namespace === 'evidence' && locale !== 'de') {
    if (id === 'changesRequested' && /Änderung(?:en)? angefordert/u.test(value)) return 'german-donor-template';
    if (id === 'commentAdded' && locale !== 'lb' && /\bzu\s+\{count\}/u.test(value)) return 'german-donor-template';
  }
  // Distinctive Nynorsk and Romanian copy appeared in Albanian and
  // Romansh. Shared labels such as Aktivitet and activ remain valid.
  if (locale === 'sq' && /administrerte tenester|belastning|systemtilstand|kodelager|eitt minutt|UTC-intervall|framdrift|utgjeving|storleiksvurdert|oppgåver|avgjerd i vurderinga|opne levert|ikkje|målingane/iu.test(value)) {
    return 'donor-language';
  }
  if (locale === 'rm' && /[ășțşţ]|\b(?:previzualizare|necunoscut|planificat|aprobat|vizualizator)\b/iu.test(value)) {
    return 'donor-language';
  }
  if (namespace === 'common' && id === 'tasksNeedExplanation' && ['bs','hr','sr-Latn'].includes(locale)
      && /^\{count\} zadat\p{L}+ [^.]+ jasnije objašnjenje\.?$/iu.test(value)) {
    return 'missing-explanation';
  }
  const words=(value.match(tokenRe)||[]).map(x=>x.toLowerCase()).filter(x=>stopWords.includes(x));
  if (phrasePatterns.some(p=>p.test(value))
      || /\b(?:samples accumulate|requests whenever they|could \p{L}+ be)\b/iu.test(value)) return 'phrase';
  return new Set(words).size>=3 ? 'english-token-cluster' : scriptMismatch(locale, value);
}

async function audit() {
  const manifest=JSON.parse(await fs.readFile(path.join(localeRoot,'manifest.json')));
  const requested=process.argv.includes('--locale')?process.argv[process.argv.indexOf('--locale')+1]:null;
  const entries=manifest.locales.filter(e=>e.tag!==manifest.sourceLocale&&(!requested||e.tag===requested));
  const source = manifest.locales.find(e => e.tag === manifest.sourceLocale);
  const originals = {};
  for (const [namespace, files] of Object.entries(source.files)) {
    const messages = {};
    for (const file of files) Object.assign(messages, JSON.parse(await fs.readFile(path.join(localeRoot,file),'utf8')));
    originals[namespace] = messages;
  }
  let totalCandidates=0;
  for(const entry of entries) {
    const matches=[];
    for(const [namespace,files] of Object.entries(entry.files)) for(const file of files) {
      const data=JSON.parse(await fs.readFile(path.join(localeRoot,file),'utf8'));
      for(const [id,msg] of Object.entries(data)) {
        const variants=typeof msg==='string' ? [[null,msg]] : Object.entries(msg?.forms||{});
        for(const [form,value] of variants) {
          if(typeof value!=='string') continue;
          const reason=contaminationReason(entry.tag,namespace,id,value,originals[namespace]?.[id]);
          if(reason) matches.push({namespace,id,...(form?{form}:{}),value,reason});
        }
      }
    }
    totalCandidates+=matches.length;
    console.log(JSON.stringify({locale:entry.tag,status:entry.status,candidates:matches.length,matches},null,2));
  }
  if(process.argv.includes('--strict') && totalCandidates) process.exitCode=1;
}
if(process.argv[1] && path.resolve(process.argv[1])===fileURLToPath(import.meta.url)) await audit();
