// Tests for ui/markdown.js: `node --test tests/ui/`.
//
// A tiny stand-in DOM that offers only what the renderer may use
// (createElement, append, textContent, className). Any HTML-parsing API —
// innerHTML, outerHTML, insertAdjacentHTML, setAttribute — throws, so a
// change that starts parsing model output as HTML fails here, not just in
// check.sh's grep.

import { test } from 'node:test';
import assert from 'node:assert/strict';

const forbidden = () => {
  throw new Error('the renderer must not parse HTML or set attributes');
};

class Node {
  constructor(tag) {
    this.tag = tag;
    this.children = [];
    this.className = '';
  }
  append(...items) {
    for (const c of items) this.children.push(typeof c === 'string' ? new Text(c) : c);
  }
  get textContent() {
    return this.children.map((c) => c.textContent).join('');
  }
  set textContent(t) {
    this.children = [new Text(String(t))];
  }
  set innerHTML(_) { forbidden(); }
  set outerHTML(_) { forbidden(); }
  insertAdjacentHTML() { forbidden(); }
  setAttribute() { forbidden(); }
}

class Text {
  constructor(t) {
    this.tag = '#text';
    this.textContent = t;
  }
}

globalThis.document = { createElement: (tag) => new Node(tag) };
const { renderMarkdown } = await import('../../ui/markdown.js');

/// The tree as nested arrays, for readable comparisons: ['p', 'text', ['strong', 'b']].
const shape = (n) => (n.tag === '#text' ? n.textContent : [n.tag, ...n.children.map(shape)]);
const render = (src, put) => renderMarkdown(src, put).children.map(shape);
const all = (n) => [n, ...(n.children || []).flatMap(all)];

test('blocks', () => {
  assert.deepEqual(render('# Title\n\nOne\ntwo\n\n- a\n- b\n\n1. x\n2) y\n\n> q1\n> q2\n\n---'), [
    ['h2', 'Title'],
    ['p', 'One', ['br'], 'two'],
    ['ul', ['li', 'a'], ['li', 'b']],
    ['ol', ['li', 'x'], ['li', 'y']],
    ['blockquote', 'q1', ['br'], 'q2'],
    ['hr'],
  ]);
  assert.deepEqual(render('###### six'), [['h6', 'six']], 'headings stop at h6');
});

test('code is kept exactly, with no markdown inside it', () => {
  assert.deepEqual(render('```js\nlet a = **b**;\n<b>x</b>\n```\nafter'), [
    ['pre', ['code', 'let a = **b**;\n<b>x</b>']],
    ['p', 'after'],
  ]);
  assert.deepEqual(render('use `a*b*c` here'), [['p', 'use ', ['code', 'a*b*c'], ' here']]);
  // An unclosed fence takes the rest of the reply as code.
  assert.deepEqual(render('~~~\nnever closed\n# not a heading'), [['pre', ['code', 'never closed\n# not a heading']]]);
});

test('emphasis', () => {
  assert.deepEqual(render('**bold `code`**, *it* and 2 * 3 * 4'), [
    ['p', ['strong', 'bold ', ['code', 'code']], ', ', ['em', 'it'], ' and 2 * 3 * 4'],
  ]);
});

test('placeholders render as typed: underscores are not emphasis', () => {
  const ph = `[${'NZ'}_${'GOV'}_ID]`;
  assert.deepEqual(render(`IRD ${ph} and snake_case_name`), [['p', `IRD ${ph} and snake_case_name`]]);
});

test('HTML in a reply stays text', () => {
  const evil = '<img src=x onerror=alert(1)><script>alert(2)</script>';
  const root = renderMarkdown(`Hi ${evil}\n\n# <b>head</b>`);
  assert.equal(all(root).filter((n) => !['div', 'p', 'h2', '#text'].includes(n.tag)).length, 0);
  assert.ok(root.textContent.includes(evil));
});

test('links and images are never live', () => {
  const https = `${'https'}://example.org/a?b=c`;
  const root = renderMarkdown(`see [the site](${https}) and ![a cat](${https}) or [x](javascript:void0)`);
  const tags = new Set(all(root).map((n) => n.tag));
  assert.ok(!tags.has('a') && !tags.has('img'), [...tags].join(','));
  const urls = all(root).filter((n) => n.className === 'link-url').map((n) => n.textContent);
  assert.deepEqual(urls, [` (${https})`, ` (${https})`, ' (javascript:void0)']);
  assert.ok(root.textContent.includes('[image: a cat]'));
});

test('the put callback receives every run of text, and only text', () => {
  const runs = [];
  const put = (parent, text) => {
    assert.equal(typeof text, 'string');
    runs.push(text);
    parent.append(text);
  };
  renderMarkdown('# H\n\nplain **bold** `code` [label](u)\n\n```\nblock\n```\n- item', put);
  assert.deepEqual(runs, ['H', 'plain ', 'bold', ' ', 'code', ' ', 'label', 'block', 'item']);
  // Link addresses never go through put, so a placeholder there is never made into a chip.
  assert.ok(!runs.includes('u'));
});

test('carriage returns and blank input', () => {
  assert.deepEqual(render('a\r\nb\r\n\r\nc'), [['p', 'a', ['br'], 'b'], ['p', 'c']]);
  assert.deepEqual(render(''), []);
  assert.deepEqual(render('\n\n  \n'), []);
});
