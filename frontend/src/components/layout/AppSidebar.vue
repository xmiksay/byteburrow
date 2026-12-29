<script setup lang="ts">
import { computed, type Component } from 'vue'
import { useRoute } from 'vue-router'
import {
  Cloud, Database, Settings, Users, Activity, Folder, Tag as TagIcon,
  ChevronLeft, ChevronRight, Share2, Camera, ScanFace, Cpu, UserRoundSearch,
} from '@lucide/vue'
import { useAuth } from '../../composables/useAuth'

const collapsed = defineModel<boolean>('collapsed', { required: true })

const route = useRoute()
const { user } = useAuth()

const NAV: { name: string; to: string; label: string; icon: Component; admin?: boolean }[] = [
  { name: 'files', to: '/files', label: 'Files', icon: Folder },
  { name: 'shared', to: '/shared', label: 'Shared with Me', icon: Share2 },
  { name: 'photos', to: '/photos', label: 'Photos', icon: Camera },
  { name: 'storages', to: '/storages', label: 'Storages', icon: Database },
  { name: 'users', to: '/users', label: 'Users', icon: Users, admin: true },
  { name: 'groups', to: '/groups', label: 'Groups', icon: Users, admin: true },
  { name: 'tags', to: '/tags', label: 'Tags', icon: TagIcon },
  { name: 'who', to: '/who', label: 'Who is this?', icon: UserRoundSearch },
  { name: 'faces', to: '/faces', label: 'Faces', icon: ScanFace },
  { name: 'shares', to: '/shares', label: 'Shares', icon: Share2 },
  { name: 'workers', to: '/workers', label: 'Workers', icon: Cpu, admin: true },
  { name: 'monitoring', to: '/monitoring', label: 'Monitoring', icon: Activity },
]

const navItems = computed(() => NAV.filter(item => !item.admin || user.value?.admin))
</script>

<template>
  <aside class="sidebar glass-panel" :class="{ collapsed }">
    <div class="logo-section">
      <Cloud class="logo-icon" :size="28" />
      <h1 v-if="!collapsed">ByteBurrow</h1>
    </div>

    <nav class="main-nav">
      <router-link
        v-for="item in navItems"
        :key="item.name"
        :to="item.to"
        class="nav-item"
        :class="{ active: route.name === item.name }"
        :title="item.label"
      >
        <component :is="item.icon" :size="20" />
        <span v-if="!collapsed">{{ item.label }}</span>
      </router-link>
    </nav>

    <div class="spacer"></div>

    <button class="nav-item collapse-btn" @click="collapsed = !collapsed">
      <ChevronLeft v-if="!collapsed" :size="20" />
      <ChevronRight v-else :size="20" />
      <span v-if="!collapsed">Collapse Sidebar</span>
    </button>

    <div class="nav-item settings">
      <Settings :size="20" />
      <span v-if="!collapsed">Settings</span>
    </div>
  </aside>
</template>

<style scoped>
.sidebar {
  display: flex;
  flex-direction: column;
  padding: 20px 12px;
  overflow: hidden;
}

.logo-section {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-bottom: 32px;
  padding: 0 12px;
}

.collapsed .logo-section {
  justify-content: center;
  padding: 0;
}

.logo-icon {
  color: var(--accent-color);
}

h1 {
  font-size: 1.25rem;
  font-weight: 600;
  background: linear-gradient(135deg, var(--accent-color), #a78bfa);
  -webkit-background-clip: text;
  background-clip: text;
  -webkit-text-fill-color: transparent;
  white-space: nowrap;
}

.main-nav {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.nav-item {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 10px 14px;
  border-radius: 10px;
  color: var(--text-secondary);
  transition: all 0.2s;
  cursor: pointer;
  border: none;
  background: transparent;
  text-align: left;
  text-decoration: none;
  width: 100%;
}

.collapsed .nav-item {
  justify-content: center;
  padding: 12px;
}

.nav-item:hover {
  background: rgba(255, 255, 255, 0.05);
  color: var(--text-primary);
}

.nav-item.active {
  background: rgba(59, 130, 246, 0.15);
  color: var(--accent-color);
}

.nav-item span {
  white-space: nowrap;
  overflow: hidden;
}

.spacer {
  flex: 1;
}

.collapse-btn {
  margin-top: auto;
}

.settings {
  margin-top: 8px;
  opacity: 0.6;
}
</style>
