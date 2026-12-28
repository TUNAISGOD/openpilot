// Generate the offline catalog from the same bytes as the server and installer.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
const src = new URL('../../../../../../carrot_settings.json', import.meta.url);
const bytes = readFileSync(src);
const { params, menu } = JSON.parse(bytes);
const locales = ['ko', 'en', 'zh'];
const localized = fn => Object.fromEntries(locales.map(l => [l, fn(l)]));
const items = params.map(p => ({
  name: p.name, group: p.group,
  labels: localized(l => {
    const prefix = { ko: '', en: 'e', zh: 'c' }[l];
    return { title: p[prefix + 'title'], descr: p[prefix + 'descr'] };
  }),
  min: p.min ?? null, max: p.max ?? null, default: p.default, step: p.unit ?? 1,
  displayUnit: p.display_unit ?? null, control: p.control ?? null, options: p.options ?? null,
  risk: p.risk ?? null, related: p.related ?? [], detailParent: p.detail_parent ?? null,
  detailSection: p.detail_section ?? null, searchOnly: p.search_only ?? false, zeroLabel: p.zero_label ?? null,
  nonzeroMin: p.nonzero_min, unitSentinels: p.unit_sentinels, hiddenBrands: p.hidden_brands, guide: p.guide,
}));
const byName = new Map(items.map(i => [i.name, i]));
function flatten(node, path = []) {
  if (node.groups?.length) return node.groups.flatMap(child => flatten(child, [...path, child]));
  if (!node.params?.length) return [];
  return [{
    id: path.length ? path.map(p => p.id).join('__') : node.id,
    labels: path.length ? localized(l => path.map(p => p[l]).join(' · ')) : null,
    items: node.params,
  }];
}
const categories = menu.map(c => ({
  id: c.id, labels: localized(l => c[l]),
  groups: c.groups.map(g => {
    const sections = flatten(g);
    const count = sections.flatMap(s => s.items).filter(k => {
      const item = byName.get(k);
      if (!item) throw Error('Unknown setting ' + k);
      return !item.searchOnly && !item.detailParent;
    }).length;
    return { id: g.id, labels: localized(l => g[l]), count, sections };
  }),
}));
const source = {
  file: 'openpilot/selfdrive/carrot_settings.json',
  sha256: createHash('sha256').update(bytes).digest('hex'),
  commit: null,
};
const target = fileURLToPath(new URL('../src/entities/settings-catalog/generated/settings-catalog.json', import.meta.url));
const generated = JSON.stringify({ source, categories, items }, null, 2) + '\n';
if (process.argv.includes('--write')) writeFileSync(target, generated);
if (readFileSync(target, 'utf8').replaceAll('\r\n', '\n') !== generated) {
  throw Error('Run node scripts/sync-catalog.mjs --write and review the updated settings baseline.');
}
console.log(items.length + ' settings, SHA-256 ' + source.sha256);
