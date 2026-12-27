import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import Thumb from './Thumb.vue'

const slots = { fallback: '<span class="fallback">icon</span>' }

describe('Thumb', () => {
  it('renders the thumbnail image with passed-through attributes', () => {
    const wrapper = mount(Thumb, {
      props: { src: '/api/storage/thumbnail/ab/mini', alt: 'a.jpg' },
      attrs: { class: 'entry-thumbnail', loading: 'lazy' },
      slots,
    })
    const img = wrapper.get('img')
    expect(img.attributes('src')).toBe('/api/storage/thumbnail/ab/mini')
    expect(img.attributes('alt')).toBe('a.jpg')
    expect(img.classes()).toContain('entry-thumbnail')
    expect(img.attributes('loading')).toBe('lazy')
    expect(wrapper.find('.fallback').exists()).toBe(false)
  })

  it('falls back to the slot when the thumbnail fails to load', async () => {
    const wrapper = mount(Thumb, { props: { src: '/api/storage/thumbnail/ab/mini' }, slots })
    await wrapper.get('img').trigger('error')
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.find('.fallback').exists()).toBe(true)
  })

  it('renders the fallback when there is no thumbnail URL', () => {
    const wrapper = mount(Thumb, { props: { src: null }, slots })
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.find('.fallback').exists()).toBe(true)
  })

  it('retries when the source changes after a failure', async () => {
    const wrapper = mount(Thumb, { props: { src: '/api/storage/thumbnail/aa/large' }, slots })
    await wrapper.get('img').trigger('error')
    await wrapper.setProps({ src: '/api/storage/thumbnail/bb/large' })
    expect(wrapper.get('img').attributes('src')).toBe('/api/storage/thumbnail/bb/large')
    expect(wrapper.find('.fallback').exists()).toBe(false)
  })
})
