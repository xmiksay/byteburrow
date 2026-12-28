<script setup lang="ts">
import { ref } from 'vue'

defineProps<{
  mode: 'preview' | 'edit'
  isMarkdown: boolean
  /** Sanitized preview HTML of the content. */
  html: string
}>()

const content = defineModel<string>({ required: true })

const editorRef = ref<HTMLTextAreaElement | null>(null)
const previewRef = ref<HTMLElement | null>(null)

// Keep the Markdown preview at the same relative position as the editor.
const syncScroll = () => {
  if (!editorRef.value || !previewRef.value) return
  const editor = editorRef.value
  const preview = previewRef.value
  const ratio = editor.scrollTop / (editor.scrollHeight - editor.clientHeight)
  preview.scrollTop = ratio * (preview.scrollHeight - preview.clientHeight)
}
</script>

<template>
  <!-- Preview Mode -->
  <div v-if="mode === 'preview'"
       class="content-preview"
       :class="{ 'markdown-body': isMarkdown, 'code-preview': !isMarkdown }"
       v-html="html">
  </div>

  <!-- Edit Mode: Markdown Split View -->
  <div v-else-if="isMarkdown" class="split-editor">
    <div class="split-editor-pane">
      <textarea
        ref="editorRef"
        v-model="content"
        class="content-editor"
        placeholder="Start typing..."
        spellcheck="false"
        @scroll="syncScroll"
      ></textarea>
    </div>
    <div class="split-divider"></div>
    <div
      ref="previewRef"
      class="split-preview-pane markdown-body"
      v-html="html"
    ></div>
  </div>

  <!-- Edit Mode: Plain textarea for non-markdown -->
  <div v-else class="editor-container">
    <textarea
      v-model="content"
      class="content-editor"
      placeholder="Start typing..."
      spellcheck="false"
    ></textarea>
  </div>
</template>

<style scoped>
.split-editor {
  height: 100%;
  display: grid;
  grid-template-columns: 1fr auto 1fr;
  overflow: hidden;
}

.split-editor-pane {
  height: 100%;
  overflow: hidden;
}

.split-divider {
  width: 1px;
  background: var(--border-color);
}

.split-preview-pane {
  height: 100%;
  overflow-y: auto;
  padding: 32px;
}

.editor-container {
  height: 100%;
  padding: 0;
}

.content-editor {
  width: 100%;
  height: 100%;
  background: none;
  border: none;
  color: #e0e0e0;
  font-family: 'JetBrains Mono', 'Fira Code', monospace;
  font-size: 1rem;
  line-height: 1.6;
  padding: 32px;
  outline: none;
  resize: none;
}

.markdown-body, .code-preview {
  height: 100%;
  overflow-y: auto;
  padding: 40px;
  color: #e0e0e0;
  line-height: 1.6;
}

.code-preview :deep(pre) {
  margin: 0;
  padding: 0;
  background: none;
}

.code-preview :deep(.hljs) {
  background: none;
  padding: 0;
  font-family: 'JetBrains Mono', 'Fira Code', monospace;
  font-size: 0.95rem;
}
</style>
