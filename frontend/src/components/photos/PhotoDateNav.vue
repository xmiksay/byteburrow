<script setup lang="ts">
import { computed } from 'vue'
import { ChevronLeft, ChevronRight, Calendar } from '@lucide/vue'
import { monthName, dateInputValue } from '../../utils/photo'

const props = defineProps<{
  year: number | null
  month: number | null
  day: number | null
  /** Years / months to offer as shortcuts (from the photos shown). */
  years: number[]
  months: number[]
}>()

const emit = defineEmits<{ select: [year: number | null, month?: number | null, day?: number | null] }>()

const shiftYear = (delta: number) => {
  if (props.year !== null) emit('select', props.year + delta)
}

const inputValue = computed(() => dateInputValue(props.year, props.month, props.day))

const onDateInput = (e: Event) => {
  const val = (e.target as HTMLInputElement).value
  if (!val) {
    emit('select', null)
    return
  }
  const [y, m, d] = val.split('-').map(p => parseInt(p))
  emit('select', y, m, d)
}
</script>

<template>
  <div class="date-nav glass-panel">
    <button class="btn-icon" @click="shiftYear(-1)" :disabled="year === null" title="Previous Year">
      <ChevronLeft :size="18" />
    </button>

    <div class="date-breadcrumbs">
      <span class="date-segment" :class="{ clickable: year !== null }" @click="emit('select', null)">
        All
      </span>
      <template v-if="year !== null">
        <ChevronRight :size="14" class="date-sep" />
        <span class="date-segment" :class="{ clickable: month !== null }" @click="emit('select', year)">
          {{ year }}
        </span>
      </template>
      <template v-if="month !== null">
        <ChevronRight :size="14" class="date-sep" />
        <span class="date-segment" :class="{ clickable: day !== null }" @click="emit('select', year, month)">
          {{ monthName(month) }}
        </span>
      </template>
      <template v-if="day !== null">
        <ChevronRight :size="14" class="date-sep" />
        <span class="date-segment">{{ day }}</span>
      </template>
    </div>

    <button class="btn-icon" @click="shiftYear(1)" :disabled="year === null" title="Next Year">
      <ChevronRight :size="18" />
    </button>

    <label class="date-picker-btn" title="Pick a date">
      <Calendar :size="16" />
      <input type="date" :value="inputValue" @input="onDateInput" class="date-input" />
    </label>
  </div>

  <div v-if="year === null && years.length > 0" class="month-picker glass-panel">
    <button v-for="y in years" :key="y" class="month-btn" @click="emit('select', y)">
      {{ y }}
    </button>
  </div>

  <div v-if="year !== null && month === null && months.length > 0" class="month-picker glass-panel">
    <button v-for="m in months" :key="m" class="month-btn" @click="emit('select', year, m)">
      {{ monthName(m) }}
    </button>
  </div>
</template>

<style scoped>
.date-nav {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
}

.date-breadcrumbs {
  display: flex;
  align-items: center;
  gap: 4px;
  font-weight: 600;
  font-size: 0.9rem;
}

.date-segment {
  color: var(--text-primary);
}

.date-segment.clickable {
  color: var(--text-secondary);
  cursor: pointer;
  transition: color 0.2s;
}

.date-segment.clickable:hover {
  color: var(--accent-color);
}

.date-sep {
  color: var(--text-secondary);
  opacity: 0.5;
}

.btn-icon {
  padding: 6px;
  border-radius: 6px;
  background: transparent;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.2s;
  display: flex;
  align-items: center;
}

.btn-icon:hover:not(:disabled) {
  color: var(--text-primary);
  background: rgba(255, 255, 255, 0.05);
}

.btn-icon:disabled {
  opacity: 0.3;
  cursor: default;
}

.date-picker-btn {
  display: flex;
  align-items: center;
  padding: 4px 8px;
  border-left: 1px solid var(--border-color);
  margin-left: 4px;
  color: var(--text-secondary);
  cursor: pointer;
  position: relative;
}

.date-picker-btn:hover {
  color: var(--accent-color);
}

.date-input {
  position: absolute;
  inset: 0;
  opacity: 0;
  width: 100%;
  cursor: pointer;
}

.month-picker {
  display: flex;
  gap: 4px;
  padding: 6px 12px;
  flex-wrap: wrap;
}

.month-btn {
  padding: 4px 10px;
  border: 1px solid var(--border-color);
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.03);
  color: var(--text-secondary);
  font-size: 0.75rem;
  cursor: pointer;
  transition: all 0.2s;
}

.month-btn:hover {
  background: rgba(59, 130, 246, 0.1);
  color: var(--accent-color);
  border-color: rgba(59, 130, 246, 0.3);
}
</style>
