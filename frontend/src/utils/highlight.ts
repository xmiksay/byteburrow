import { marked } from 'marked'
import { markedHighlight } from 'marked-highlight'
import DOMPurify from 'dompurify'
import hljs from 'highlight.js'

// Configure marked to use highlight.js
marked.use(markedHighlight({
  langPrefix: 'hljs language-',
  highlight(code: string, lang: string) {
    const language = hljs.getLanguage(lang) ? lang : 'plaintext'
    return hljs.highlight(code, { language }).value
  }
}))

export const isMarkdownPath = (path: string): boolean => {
  const lower = path.toLowerCase()
  return lower.endsWith('.md') || lower.endsWith('.markdown')
}

/**
 * Sanitized HTML preview of a text file: rendered Markdown for `.md`, else the
 * source highlighted by its extension (auto-detected when unknown).
 */
export const renderTextPreview = (path: string, content: string): string => {
  if (!content) return ''

  if (isMarkdownPath(path)) {
    return DOMPurify.sanitize(marked.parse(content) as string)
  }

  const ext = path.split('.').pop()?.toLowerCase() || ''
  const lang = hljs.getLanguage(ext) ? ext : undefined
  const result = lang
    ? hljs.highlight(content, { language: lang })
    : hljs.highlightAuto(content)

  return DOMPurify.sanitize(`<pre><code class="hljs language-${result.language || 'plaintext'}">${result.value}</code></pre>`)
}
