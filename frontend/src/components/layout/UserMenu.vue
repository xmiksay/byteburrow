<script setup lang="ts">
import { ref, type Directive } from 'vue'
import { useRouter } from 'vue-router'
import { LogOut, UserCircle, Key, KeyRound, Printer } from '@lucide/vue'
import { useAuth } from '../../composables/useAuth'

const emit = defineEmits<{ changePassword: []; logout: [] }>()

const router = useRouter()
const { user } = useAuth()

const open = ref(false)

type ClickOutsideEl = HTMLElement & { clickOutsideEvent?: (event: Event) => void }

// Close the menu on a click anywhere else.
const vClickOutside: Directive<ClickOutsideEl, (event: Event) => void> = {
  mounted(el, binding) {
    el.clickOutsideEvent = (event: Event) => {
      if (!(el === event.target || el.contains(event.target as Node))) {
        binding.value(event)
      }
    }
    document.addEventListener('click', el.clickOutsideEvent)
  },
  unmounted(el) {
    if (el.clickOutsideEvent) document.removeEventListener('click', el.clickOutsideEvent)
  },
}

const choose = (action: () => void) => {
  open.value = false
  action()
}
</script>

<template>
  <div class="user-menu-container" v-click-outside="() => (open = false)">
    <div class="user-info glass-panel clickable" @click="open = !open">
      <UserCircle :size="20" />
      <div class="user-details">
        <span class="user-name">{{ user?.name || user?.username }}</span>
        <span class="user-role">{{ user?.admin ? 'Admin' : 'User' }}</span>
      </div>
    </div>

    <transition name="fade">
      <div v-if="open" class="user-dropdown glass-panel">
        <button class="dropdown-item" @click="choose(() => emit('changePassword'))">
          <Key :size="16" />
          <span>Change Password</span>
        </button>
        <button class="dropdown-item" @click="choose(() => router.push('/app-passwords'))">
          <KeyRound :size="16" />
          <span>App Passwords</span>
        </button>
        <button class="dropdown-item" @click="choose(() => router.push('/ftp-drops'))">
          <Printer :size="16" />
          <span>FTP Drops</span>
        </button>
        <div class="dropdown-divider"></div>
        <button class="dropdown-item danger" @click="choose(() => emit('logout'))">
          <LogOut :size="16" />
          <span>Logout</span>
        </button>
      </div>
    </transition>
  </div>
</template>

<style scoped>
.user-menu-container {
  position: relative;
}

.user-info {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 8px 16px;
}

.user-details {
  display: flex;
  flex-direction: column;
}

.user-name {
  font-weight: 500;
  font-size: 0.85rem;
}

.user-role {
  font-size: 0.7rem;
  color: var(--text-secondary);
}

.user-info.clickable {
  cursor: pointer;
  padding: 8px 16px;
  border: 1px solid transparent;
  transition: all 0.2s;
}

.user-info.clickable:hover {
  background: rgba(255, 255, 255, 0.08);
  border-color: rgba(255, 255, 255, 0.1);
}

.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.2s ease;
}

.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}

.user-dropdown {
  position: absolute;
  top: 100%;
  right: 0;
  margin-top: 8px;
  width: 200px;
  background: #1e1e1e;
  border: 1px solid var(--border-color);
  border-radius: 8px;
  overflow: hidden;
  z-index: 100;
  box-shadow: 0 4px 20px rgba(0, 0, 0, 0.5);
  display: flex;
  flex-direction: column;
}

.dropdown-item {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 12px 16px;
  width: 100%;
  background: none;
  border: none;
  color: var(--text-primary);
  text-align: left;
  cursor: pointer;
  transition: background 0.2s;
  font-size: 0.9rem;
}

.dropdown-item:hover {
  background: rgba(255, 255, 255, 0.05);
}

.dropdown-item.danger {
  color: #ef4444;
}

.dropdown-item.danger:hover {
  background: rgba(239, 68, 68, 0.1);
}

.dropdown-divider {
  height: 1px;
  background: var(--border-color);
  margin: 4px 0;
}
</style>
