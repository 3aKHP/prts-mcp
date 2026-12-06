import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const GITHUB = new URL('../../.github/', import.meta.url);
const SECURITY_URL = 'https://github.com/3aKHP/prts-mcp/blob/main/SECURITY.md';
const ENCRYPTOR = 'https://3akhp.github.io/prts-mcp/seal/';
const PUBLIC_KEY = '.github/private-context.pub';
const LABELS = new Set(['bug', 'enhancement', 'documentation', 'question', 'needs-decision']);
const TYPES = new Set(['markdown', 'textarea', 'input', 'dropdown', 'checkboxes']);

function readTemplate(path) {
  const source = new TextDecoder('utf-8', { fatal: true }).decode(readFileSync(new URL(path, GITHUB)));
  assert.ok(source.trim(), `${path} must be non-empty`);
  assert.doesNotMatch(source, /\r/, `${path} must use LF line endings`);
  if (path.endsWith('.yml')) assert.doesNotMatch(source, /^ *\t/m, `${path} has tab indentation`);
  return source;
}

// Read siblings in the templates' block-style YAML, keeping nested text with its parent.
function blocks(source) {
  const lines = source.split('\n').filter((line) => !/^ *(?:#.*)?$/.test(line));
  const indent = lines[0]?.match(/^ */)[0] ?? '';
  const entries = [];
  for (const line of lines) {
    assert.ok(line.startsWith(indent), `Unexpected YAML indentation in ${line}`);
    const text = line.slice(indent.length);
    if (text.startsWith(' ')) entries[entries.length - 1] += `\n${text}`;
    else entries.push(text);
  }
  return entries;
}

function mapping(source) {
  const fields = new Map();
  for (const entry of blocks(source)) {
    const match = /^([\w-]+):(?=[ \t\n]|$)[ \t]*([\s\S]*)$/.exec(entry);
    assert.ok(match, `Expected a YAML key in ${entry}`);
    const [, key, value] = match;
    assert.ok(!fields.has(key), `Duplicate YAML key ${key}`);
    fields.set(key, value);
  }
  return fields;
}

function sequence(source, name) {
  if (source?.trim() === '[]') return [];
  assert.ok(source?.startsWith('\n'), `${name} must be a YAML list`);
  return blocks(source).map((entry) => {
    assert.match(entry, /^-(?= |\n|$)/, `Expected a list item in ${name}`);
    return ` ${entry.slice(1)}`;
  });
}

function scalar(source, name) {
  const match = /^(?:"([^"\n]*)"|'([^'\n]*)'|([^"'\[\]{}#|>&*!%@`\n][^\n]*?))(?: +#.*)?$/.exec(source?.trim() ?? '');
  assert.ok(match, `${name} must be a non-empty scalar`);
  const [, doubleQuoted, singleQuoted, plain] = match;
  const value = doubleQuoted ?? singleQuoted ?? plain;
  assert.ok(value.trim() && !/:(?:\s|$)/.test(plain ?? ''), `${name} must be a non-empty scalar`);
  return value;
}

function checkEncryptionReferences(source, name) {
  for (const reference of [ENCRYPTOR, PUBLIC_KEY]) {
    assert.ok(source?.includes(reference), `${name} must reference ${reference}`);
  }
}

test('issue template config enables blank issues and links to SECURITY.md', () => {
  const config = mapping(readTemplate('ISSUE_TEMPLATE/config.yml'));
  assert.match(config.get('blank_issues_enabled') ?? '', /^true(?:[ \t]+#.*)?[ \t]*$/,
    'blank_issues_enabled must be true');
  const links = sequence(config.get('contact_links'), 'contact_links').map(mapping);
  assert.ok(links.some((link) => scalar(link.get('url'), 'contact_links URL') === SECURITY_URL),
    `contact_links must include ${SECURITY_URL}`);
});

for (const file of ['bug_report.yml', 'feature_request.yml']) {
  test(`${file} has valid issue form fields`, () => {
    const form = mapping(readTemplate(`ISSUE_TEMPLATE/${file}`));
    for (const key of ['name', 'description', 'title']) scalar(form.get(key), key);
    for (const label of sequence(form.get('labels'), 'labels')) {
      assert.ok(LABELS.has(scalar(label, 'label')), `Unknown repository label ${label.trim()}`);
    }

    const body = sequence(form.get('body'), 'body').map(mapping);
    assert.ok(body.length, 'body must contain at least one item');
    const items = new Map();
    for (const [index, item] of body.entries()) {
      const type = scalar(item.get('type'), `body[${index}].type`);
      assert.ok(TYPES.has(type), `Unknown body item type ${type}`);
      if (!item.has('id')) continue;
      const id = scalar(item.get('id'), `body[${index}].id`);
      assert.ok(!items.has(id), `Duplicate body item ID ${id}`);
      items.set(id, item);
    }

    if (file === 'bug_report.yml') {
      assert.equal(scalar(body[0].get('type'), 'first item type'), 'markdown');
      const encrypted = items.get('encrypted_context');
      assert.equal(scalar(encrypted?.get('type'), 'encrypted_context type'), 'textarea');
      const attributes = mapping(encrypted.get('attributes') ?? '');
      assert.ok(!encrypted.has('render') && !attributes.has('render'), 'encrypted_context must omit render');
      checkEncryptionReferences(attributes.get('description'), 'encrypted_context');

      const channel = items.get('channel');
      assert.equal(scalar(channel?.get('type'), 'channel type'), 'dropdown');
      const options = sequence(mapping(channel.get('attributes') ?? '').get('options'), 'channel options');
      assert.ok(options.some((option) => /(?:^| \/ )N\/A or unknown$/.test(scalar(option, 'channel option'))),
        'channel must include an N/A or unknown option');
    }
  });
}

test('memo has YAML front matter and an Encrypted Context section', () => {
  const memo = readTemplate('ISSUE_TEMPLATE/memo.md');
  const match = /^---\n([\s\S]*?)\n---(?:\n|$)/.exec(memo);
  assert.ok(match, 'memo.md must start with --- delimited front matter');
  const [frontMatter, yaml] = match;
  assert.doesNotMatch(yaml, /^ *\t/m, 'memo.md front matter has tab indentation');
  const fields = mapping(yaml);
  for (const key of ['name', 'about', 'title']) scalar(fields.get(key), key);
  assert.match(fields.get('labels') ?? '', /^\[\](?:[ \t]+#.*)?[ \t]*$/, 'memo.md labels must be []');
  const section = memo.slice(frontMatter.length).split(/^##? /m)
    .find((part) => /^(?:[^\n]* \/ )?Encrypted Context[ \t]*\n/.test(part));
  assert.ok(section, 'memo.md must have an Encrypted Context section');
  checkEncryptionReferences(section, 'memo.md Encrypted Context section');
});

test('default pull request template includes its grade and headings', () => {
  const source = readTemplate('pull_request_template.md');
  assert.match(source, /^Grade:/m);
  assert.match(source, /^## Summary[ \t]*$/m);
  assert.match(source, /^## Test plan[ \t]*$/m);
  assert.match(source, /^## Open items[ \t]*$/m);
});

test('release pull request template covers selection, CI and back-merge', () => {
  const source = readTemplate('PULL_REQUEST_TEMPLATE/release.md');
  for (const text of ['--template .github/PULL_REQUEST_TEMPLATE/release.md', 'versions.json', 'CHANGELOG', 'Full CI gate']) {
    assert.ok(source.includes(text), `release.md must include ${text}`);
  }
  assert.match(source, /^- \[[ x]\] .*\bReopen\b.*(?:回灌至|back-merge to) `develop`/m,
    'release.md must include the Reopen back-merge to develop');
});
