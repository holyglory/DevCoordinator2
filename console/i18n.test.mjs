// The existing rendered journey covers interaction/persistence. These isolated
// cases cover locale negotiation and catalog faults not expressible by a click.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { acceptLanguages, browserLocales, canonicalLocale, createCatalog, formatMessage, intlLocales, intlFormatter, localeCookie, matchLocale, recentLocales } from './i18n-core.mjs';
import { contaminationReason } from '../scripts/locales/audit-contamination.mjs';
const manifest = JSON.parse(await readFile(new URL('./locales/manifest.json', import.meta.url)));
const fixture = { ...manifest, locales: manifest.locales.map(entry => ({ ...entry, status: 'enabled' })) };

test('catalog review catches donor fragments, wrong alphabets and broken words', () => {
  for(const locale of ['sr-Cyrl','el','bg','tr','et','fr','nl','ru','hy']) {
    for(const value of ['{count} Änderung angefordert','{count} Änderungen angefordert']) {
      assert.equal(contaminationReason(locale,'evidence','changesRequested',value),'german-donor-template');
    }
    assert.equal(contaminationReason(locale,'evidence','commentAdded','коментар zu {count} опција'),'german-donor-template');
  }
  assert.equal(contaminationReason('uk','common','loading','Loading screenshot'),'phrase');
  assert.equal(contaminationReason('uk','common','detail','Your current task and history'),'english-token-cluster');
  assert.equal(contaminationReason('lv','common','error_conflict','Mēģiniet vēlreiz. Your task is still open.'),'english-token-cluster');
  for (const [locale, text] of [
    ['de', 'Ablehnened'], ['nl', 'Afwijzened'], ['fr', 'Revueed'], ['it', 'Nascondied'],
    ['pl', 'Pokaż wdrożenies ({value2})'], ['pl', 'zgłoszony sygnałs'], ['pt', 'implementaçãos'],
    ['es', 'Componenteees'], ['es', 'señal comunicadas'], ['da', 'implementerings'],
  ]) assert.equal(contaminationReason(locale, 'common', 'label', text), 'malformed-inflection', text);
  for (const [locale, text] of [
    ['de', 'Abgelehnt'], ['da', 'Implementeringsstatus'], ['nl', 'Taakstatus'], ['pl', 'Wdrożenia'],
    ['es', 'Componentes'], ['et', 'Andmed'], ['hr', 'Pregled'], ['mt', 'Qiegħed'], ['nn', 'Rapportering'],
  ]) assert.equal(contaminationReason(locale, 'common', 'label', text), null, text);
  for (const [locale, text] of [
    ['cnr-Latn', 'Kapacitet računарa'], ['cnr-Cyrl', 'Stono računар'],
    ['ru', 'задачаs'], ['ru', 'Отклонитьed'], ['sr-Cyrl', 'Коришћење Codexа'],
  ]) assert.equal(contaminationReason(locale, 'common', 'label', text), 'mixed-alphabet-word', text);
  for (const [locale, text] of [
    ['cnr-Cyrl', 'Napredak'], ['sr-Latn', 'Активно'], ['cnr-Latn', 'Izaberi језик'],
    ['mk', 'Нова invitation'], ['mk', 'Нема summary за {name}.'],
  ]) assert.equal(contaminationReason(locale, 'common', 'label', text), 'unexpected-script', text);
  for (const [locale, text] of [
    ['ga', 'Aistriúchán Gaeilge: CPU'], ['lb', 'Lëtzebuergesch: timed-out'],
    ['mt', 'Traduzzjoni Maltija: degraded'], ['ro', 'Traducere română: host'],
    ['mk', 'Македонски превод: warning'], ['sk', 'Slovenčina: interrupted'],
    ['sl', 'Slovenščina: superseded'], ['rm', 'Rumantsch: applying'],
  ]) assert.equal(contaminationReason(locale, 'common', 'label', text, text.split(': ')[1]), 'prefixed-source', text);
  for (const [locale, id, text] of [
    ['sk', 'tasksNeedExplanation', '{count} úlohy potreba jeden clearer vysvetlenie. Agents see tieto requests whenever they čítať alebo aktualizovať ten plán.'],
    ['mt', 'no_history_for_this_window_yet_samples_accumulat_f6c3ff', 'le storja għal dan tieqa għadu. Samples accumulate waqt il kordinatur ġirjiet.'],
    ['sl', 'more_output_could_not_be_loaded_07793e', 'več izhod could ne be naloženo'],
  ]) assert.equal(contaminationReason(locale, 'common', id, text), 'phrase', text);
  assert.equal(contaminationReason('mt', 'common', 'label', 'Traduzzjoni Maltija: {count} sets',
    {argument:'count',forms:{one:'{count} set',other:'{count} sets'}}), 'prefixed-source');
  for (const [locale, text] of [
    ['sq', 'Minne i administrerte tenester'], ['sq', 'Ingen utgjeving planlagt'],
    ['sq', 'Målingane kunne ikkje lastast inn.'], ['rm', 'previzualizare solicitată'],
    ['rm', 'sănătos'],
  ]) assert.equal(contaminationReason(locale, 'common', 'status', text), 'donor-language', text);
  for (const [locale, text] of [
    ['bs', '{count} zadataka treba jasnije objašnjenje.'],
    ['hr', '{count} zadatka trebaju jasnije objašnjenje.'],
    ['sr-Latn', '{count} zadatak zahteva jasnije objašnjenje.'],
  ]) assert.equal(contaminationReason(locale, 'common', 'tasksNeedExplanation', text), 'missing-explanation', text);
});
test('catalog review preserves German, valid loans, technical examples and translated messages', () => {
  for(const [locale,namespace,id,value] of [
    ['de','evidence','changesRequested','{count} Änderungen angefordert'],
    ['de','evidence','commentAdded','Kommentar zu {count} Optionen'],
    ['lb','evidence','commentAdded','Bemierkung zu {count} Optiounen'],
    ['tr','shell','view_plan','Plan'],['et','tests','test_532eaa','Test'],
    ['el','evidence','changesRequested','Ζητήθηκαν {count} αλλαγές'],
    ['sr-Cyrl','evidence','commentAdded','Коментар је додат за {count} опције'],
    ['cnr-Cyrl','usage','label','Употреба Codex-а и Docker слике ({count})'],
    ['cnr-Cyrl','health','label','CPU p95'],
    ['bg','common','apiEquivalentUsd','По цени на API, USD'],
    ['cnr-Cyrl','auth','help','Упишите GOOGLE_CLIENT_ID у .env'],
    ['cnr-Latn','common','label','Kapacitet računara'],
    ['mk','glossary','languages','en, ru, pt-BR'],
    ['mk','common','example','Ознака {name}…'],
    ['lv','common','error_conflict','Šis ieraksts ir mainījies. Pārlādējiet to, pirms mēģināt vēlreiz.'],
    ['uk','admin','telegram_acdd1e','Telegram'],['uk','glossary','en_ru_pt_br_3c5dc6','en, ru, pt-BR'],
  ]) assert.equal(contaminationReason(locale,namespace,id,value),null,value);
  assert.equal(contaminationReason('ga', 'health', 'cpu', 'CPU', 'CPU'), null);
  assert.equal(contaminationReason('bg', 'common', 'apiEquivalentUsd', 'API price, USD'), 'unexpected-script');
  assert.equal(contaminationReason('sk', 'common', 'status', 'Slovenčina: aktívna', 'active'), null);
  assert.equal(contaminationReason('ro', 'tests', 'info', 'Sumă: SHA-256', 'SHA-256'), null);
  assert.equal(contaminationReason('sl','common','tasksNeedExplanation','Agenti te zahteve vidijo pri branju ali posodabljanju načrta.'), null);
  for (const [locale, text] of [
    ['nn', 'Opne levert resultat'], ['ro', 'în așteptare'], ['rm', 'Project activ'],
    ['sq', 'Intervali UTC'], ['sq', 'Aktivitet'], ['sq', 'Memoria e shërbimeve të menaxhuara'],
    ['bs', '{count} zadataka treba jasnije objašnjenje. Agenti to vide kad god čitaju ili ažuriraju plan.'],
  ]) assert.equal(contaminationReason(locale, 'common', 'tasksNeedExplanation', text), null, text);
});

test('locale matching preserves script and follows ordered supported browser preferences', () => {
  for (const [input, output] of [['uk-UA','uk'], ['ru-RU','ru'], ['de-AT','de'], ['zh-TW','zh-Hant'], ['zh-HK','zh-Hant'], ['zh-CN','zh-Hans'], ['zh-SG','zh-Hans'], ['zh','zh-Hans'], ['sr-Latn-RS','sr-Latn'], ['sr-RS','sr-Cyrl'], ['no-NO','nb']]) assert.equal(matchLocale(input, fixture.locales), output, input);
  assert.equal(matchLocale('xx-XX', fixture.locales), null);
  assert.equal(matchLocale('../../uk', fixture.locales), null);
  assert.equal(canonicalLocale('zh-hant-tw'), 'zh-Hant-TW');
  assert.deepEqual(browserLocales(['xx-XX','uk-UA','uk','zh-TW'], fixture.locales), ['uk','zh-Hant']);
  assert.deepEqual(recentLocales(['fr','de','fr','ru','ja','ko'], ['uk-UA','de-DE'], fixture.locales), ['fr','de','ru','ja','ko','uk']);
});
test('enabled catalogs match; cookies and weighted headers are validated', () => {
  assert.equal(matchLocale('uk-UA', manifest.locales), 'uk');
  assert.deepEqual(acceptLanguages('fr;q=0.3,uk-UA,ru;q=0,en;q=broken,de;q=0.8'), ['uk-UA','de','fr']);
  assert.equal(localeCookie('dc2_session=opaque; dc2-locale=zh-Hant'), 'zh-Hant');
  assert.equal(localeCookie('dc2-locale=%E0%A4%A'), null);
  assert.equal(localeCookie('dc2-locale=../../other'), null);
});
test('plural messages follow the selected language without evaluating markup', () => {
  const message = { argument: 'count', forms: { one: '{count} задача', few: '{count} задачі', many: '{count} задач', other: '{count} задачі' } };
  assert.equal(formatMessage(message, { count: 1 }, 'uk'), '1 задача');
  assert.equal(formatMessage(message, { count: 2 }, 'uk'), '2 задачі');
  assert.equal(formatMessage(message, { count: 5 }, 'uk'), '5 задач');
  assert.equal(formatMessage('Name: {name}', { name: '<img onerror=alert(1)>' }), 'Name: <img onerror=alert(1)>');
  assert.throws(() => formatMessage('Name: {name}', {}), /Missing/);
});
test('declared Intl fallbacks format unsupported languages without changing English fallback grammar', async () => {
  const m={sourceLocale:'en',locales:[{tag:'en',files:{shell:['en']}},{tag:'qaa',intlFallbacks:['uk'],files:{shell:['qaa']}}]};
  const source={number:'Value: {value}',missing:{argument:'count',forms:{one:'{count} item',other:'{count} items'}}};
  const translated={number:'Значення: {value}'};
  const catalog=createCatalog(m,async file=>file==='en'?source:translated);
  await catalog.ensure('qaa',['shell']);
  assert.deepEqual(intlLocales('qaa',m),['qaa','uk','en']);
  for (const locale of ['en', 'uk', 'fr', 'qaa', 'en']) {
    const locales = intlLocales(locale, m);
    for (const options of [{}, { style: 'percent', maximumFractionDigits: 1 }, { notation: 'compact', maximumFractionDigits: 0 }, { minimumFractionDigits: 2, maximumFractionDigits: 2 }]) {
      assert.equal(intlFormatter('NumberFormat', locales, options).format(1234.56), new Intl.NumberFormat(locales, options).format(1234.56));
    }
  }
  assert.equal(intlFormatter('NumberFormat', 'en', { maximumFractionDigits: null }).format(1.5), '2');
  assert.throws(() => intlFormatter('NumberFormat', 'en', { maximumFractionDigits: NaN }), RangeError);
  assert.equal(intlFormatter('NumberFormat', 'en', Object.create({ style: 'percent' })).format(0.5), '50%');
  assert.equal(catalog.message('qaa','shell.number',{value:1.5}),'Значення: 1,5');
  assert.equal(catalog.message('qaa','shell.missing',{count:2}),'2 items');
  assert.deepEqual(intlLocales('rm',manifest),['rm','en']);
  m.locales[1].intlFallbacks=['uk','uk','../de',null];
  assert.deepEqual(intlLocales('qaa',m),['qaa','uk','en']);
});
test('multiple fragments merge, concurrent reads deduplicate, and failures remain retryable', async () => {
  let failure = true; let reads = 0;
  const m = { sourceLocale: 'en', locales: [{ tag:'en',files:{ shell:['en/a','en/b'] } },{ tag:'uk',files:{ shell:['uk/a','uk/b'] } }] };
  const data = {'en/a':{hello:'Hello'},'en/b':{count:'Count {n}'},'uk/a':{hello:'Вітаємо'},'uk/b':{count:'Кількість {n}'}};
  const catalog = createCatalog(m, async name => { reads++; if(failure && name === 'uk/b') throw Error('download');return data[name]; });
  await Promise.all([catalog.ensure('uk',['shell']), catalog.ensure('uk',['shell'])]);
  assert.equal(reads,4);
  assert.equal(catalog.message('uk','shell.hello'),'Hello');
  failure=false;await catalog.ensure('uk',['shell']);
  assert.equal(reads,6);assert.equal(catalog.message('uk','shell.count',{n:7}),'Кількість 7');
  await catalog.ensure('uk',['shell']);assert.equal(reads,6);
});
test('duplicate keys are rejected and invalid translated placeholders fall back to English', async () => {
  const m = { sourceLocale:'en',locales:[{tag:'en',files:{shell:['a','b']}},{tag:'uk',files:{shell:['c']}}]};
  await assert.rejects(createCatalog(m,async()=>({x:'x'})).ensure('en',['shell']),/Duplicate/);
  const data={a:{x:'Hello {name}'},b:{y:'Other'},c:{x:'Bad {missing}'}};
  const catalog=createCatalog(m,async name=>data[name]);await catalog.ensure('uk',['shell']);
  assert.equal(catalog.message('uk','shell.x',{name:'Test'}),'Hello Test');
  assert.equal(catalog.message('uk','shell.y'),'Other');
});

test('source validation distinguishes duplicate members and checks every translated plural', async () => {
  const { duplicateKeys } = await import('../scripts/locales/json-members.mjs');
  assert.deepEqual(duplicateKeys('{"name":"One","name":"Two"}'), ['name']);
  assert.deepEqual(duplicateKeys('{"x":{"one":"a","one":"b"}}'), ['one']);
  assert.deepEqual(duplicateKeys('{"x":{"name":"One"},"y":{"name":"One"}}'), []);
  assert.deepEqual(duplicateKeys('{"message":"name name name","escaped":"\\\"name\\\""}'), []);
  assert.deepEqual(duplicateKeys('{"list":[{}, {"x":1}],"empty":{}}'), []);
  assert.throws(() => duplicateKeys('{broken JSON}'));
  const { sourceMatches } = await import('../scripts/locales/source-matches.mjs');
  const source = {argument:'count',forms:{one:'{count} task',other:'{count} tasks'}};
  const localized = {argument:'count',forms:{
    one:'{count} tasc', other:'{count} tasc', few:'{count} tasks', many:'{count} tasks', two:'{count} thasc',
  }};
  assert.deepEqual(sourceMatches(source, localized), [
    {form:'few',value:'{count} tasks'}, {form:'many',value:'{count} tasks'},
  ]);
  assert.deepEqual(sourceMatches(source, {forms:{other:'{count} task'}}), [{form:'other',value:'{count} task'}]);
  assert.deepEqual(sourceMatches('API', 'API'), [{form:null,value:'API'}]);
  assert.deepEqual(sourceMatches('Name', 'Numm'), []);
  assert.deepEqual(sourceMatches(source, undefined), []);
});
