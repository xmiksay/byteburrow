import { describe, it, expect } from 'vitest'
import { isMarkdownPath, renderTextPreview } from './highlight'

describe('isMarkdownPath', () => {
  it('matches .md and .markdown case-insensitively', () => {
    expect(isMarkdownPath('a/README.MD')).toBe(true)
    expect(isMarkdownPath('notes.markdown')).toBe(true)
    expect(isMarkdownPath('main.rs')).toBe(false)
  })
})

describe('renderTextPreview', () => {
  it('is empty for empty content', () => {
    expect(renderTextPreview('a.md', '')).toBe('')
  })

  it('renders Markdown and strips scripts', () => {
    const html = renderTextPreview('a.md', '# Title\n\n<script>alert(1)</script>')
    expect(html).toContain('<h1>Title</h1>')
    expect(html).not.toContain('<script')
  })

  it('highlights source by extension', () => {
    const html = renderTextPreview('x.json', '{"a": 1}')
    expect(html).toMatch(/^<pre><code class="hljs language-json">/)
  })
})
