import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import Thumb from './Thumb.vue'
import FileIcon from './FileIcon.vue'
import { thumbSrc } from '../utils/file'

const HASH = 'ab'.repeat(32)
const slots = { fallback: '<span class="fallback">icon</span>' }

describe('Thumb', () => {
  it('renders the thumbnail image with passed-through attributes', () => {
    const wrapper = mount(Thumb, {
      props: { src: thumbSrc(HASH, true, 'mini'), category: 'image', alt: 'a.jpg' },
      attrs: { class: 'entry-thumbnail', loading: 'lazy' },
    })
    const img = wrapper.get('img')
    expect(img.attributes('src')).toBe(`/thumbnail/${HASH}/mini`)
    expect(img.attributes('alt')).toBe('a.jpg')
    expect(img.classes()).toContain('entry-thumbnail')
    expect(img.attributes('loading')).toBe('lazy')
    expect(wrapper.findComponent(FileIcon).exists()).toBe(false)
  })

  it('shows the category icon, with no request, when no thumbnail is stored', () => {
    const wrapper = mount(Thumb, { props: { src: thumbSrc(HASH, false, 'mini'), category: 'pdf' } })
    expect(wrapper.find('img').exists()).toBe(false)
    const icon = wrapper.getComponent(FileIcon)
    expect(icon.props('category')).toBe('pdf')
    expect(icon.attributes('style')).toContain('/icons/pdf.svg')
  })

  it('falls back to the icon when the thumbnail fails to load', async () => {
    const wrapper = mount(Thumb, { props: { src: thumbSrc(HASH, true, 'small'), category: 'image' } })
    await wrapper.get('img').trigger('error')
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.getComponent(FileIcon).props('category')).toBe('image')
  })

  it('lets the fallback slot replace the default icon', () => {
    const wrapper = mount(Thumb, { props: { src: null, category: 'image' }, slots })
    expect(wrapper.find('.fallback').exists()).toBe(true)
    expect(wrapper.findComponent(FileIcon).exists()).toBe(false)
  })

  it('retries when the source changes after a failure', async () => {
    const other = 'cd'.repeat(32)
    const wrapper = mount(Thumb, { props: { src: thumbSrc(HASH, true, 'large'), category: 'image' } })
    await wrapper.get('img').trigger('error')
    await wrapper.setProps({ src: thumbSrc(other, true, 'large') })
    expect(wrapper.get('img').attributes('src')).toBe(`/thumbnail/${other}/large`)
  })
})
