#!/usr/bin/env node
/**
 * web_oracle.mjs — runs the REAL web_fetch plugin (web-fetch-focus.mjs, read-only oracle) against the
 * frozen pages in scratch/web/pages, and records its output in scratch/web/oracle.jsonl.
 *
 * For each frozen page NN.{html,json} it builds a fake ctx with the same shape the plugin expects
 * (ctx.effect calls the function, ctx.tools.register captures the tool, ctx.web.fetch returns the
 * frozen body as a WebFetchResult: {url, statusCode, body: {kind, content}, truncated}), runs
 * apply() with default options, and executes the captured tool three times per page:
 *   1. its own query (from the session log; null when the page had none)
 *   2. no query
 *   3. a query of 3 words taken from the first heading of the page (first 3 words of the first
 *      section body when the page has no heading at all — e.g. plain-text bodies)
 *
 * Output: one JSON line per case {file, query, text, mode, omitted, total} — 120 cases for 40 pages.
 * Usage: node tools/web_oracle.mjs [path-to-web-fetch-focus.mjs]
 */
import { readFileSync, writeFileSync, readdirSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO = join(HERE, '..')
const PAGES = join(REPO, 'scratch', 'web', 'pages')
const OUT = join(REPO, 'scratch', 'web', 'oracle.jsonl')
const ORACLE = process.argv[2]
  ?? '/home/jkzero/local-llm-lab/plugins/dsh-preset-standard-light/lib/web-fetch-focus.mjs'

const plugin = await import(pathToFileURL(ORACLE).href)
const { apply, cleanBlocks, sectionsOf, sectionsOfBody } = plugin

/** Fake ctx: effect calls the function, tools.register captures, web.fetch replays the frozen body. */
function makeCtx(page, content) {
  let tool = null
  const ctx = {
    effect: (fn) => fn(),
    tools: { register: (t) => { tool = t; return tool } },
    web: {
      fetch: async () => ({
        url: page.finalUrl ?? page.url,
        statusCode: page.status,
        body: { kind: page.kind, content },
        truncated: false,
      }),
    },
  }
  return { ctx, tool: () => tool }
}

/** 3 words from the first heading; body fallback when the page has no heading (plain text). */
function headingQuery(content, kind) {
  const sections = kind === 'html'
    ? sectionsOf(cleanBlocks(content))
    : sectionsOfBody({ kind, content })
  for (const s of sections) {
    if (s.heading) {
      const words = s.heading.split(' ').filter(Boolean)
      if (words.length) return { query: words.slice(0, 3).join(' '), source: 'heading', words: words.length }
    }
  }
  for (const s of sections) {
    if (s.body.trim()) {
      const words = s.body.trim().split(/\s+/)
      return { query: words.slice(0, 3).join(' '), source: 'body-fallback', words: words.length }
    }
  }
  return null
}

const files = readdirSync(PAGES).filter(f => /^\d+\.json$/.test(f)).sort()
const lines = []
const stats = { pages: 0, headingFallback: 0, shortHeading: 0 }
for (const f of files) {
  const nn = f.replace(/\.json$/, '')
  const page = JSON.parse(readFileSync(join(PAGES, f), 'utf8'))
  const content = readFileSync(join(PAGES, `${nn}.html`), 'utf8')
  const hq = headingQuery(content, page.kind)
  if (!hq) { console.error(`page ${nn}: empty body, no heading query possible`); continue }
  if (hq.source === 'body-fallback') stats.headingFallback++
  if (hq.words < 3) stats.shortHeading++

  const { ctx, tool } = makeCtx(page, content)
  apply(ctx) // default options
  const t = tool()
  if (!t) throw new Error(`page ${nn}: web_fetch tool was not registered`)

  const runs = [
    page.query || null, // 1. its own query
    null,               // 2. no query
    hq.query,           // 3. 3 words from a heading
  ]
  for (const query of runs) {
    const args = query === null ? { url: page.url } : { url: page.url, query }
    const value = await t.execute(args)
    lines.push(JSON.stringify({
      file: `${nn}.html`,
      query,
      text: value.text,
      mode: value.mode,
      omitted: value.omitted,
      total: value.total,
    }))
  }
  stats.pages++
  console.error(`${nn}: ${page.kind} status=${page.status} q=${page.query ? 'yes' : 'no'} heading-query="${hq.query}" (${hq.source})`)
}

writeFileSync(OUT, lines.join('\n') + '\n')
console.error(`wrote ${lines.length} cases to ${OUT} — pages=${stats.pages} heading-fallback=${stats.headingFallback} short-heading=${stats.shortHeading}`)
// AbortSignal.timeout timers inside execute() may linger; exit once the file is written.
process.exit(0)
