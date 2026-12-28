<script setup lang="ts">
import { ref, onMounted, watch, computed } from 'vue'
import { useRouter, useRoute } from 'vue-router'
import { Search } from '@lucide/vue'
import Login from './components/Login.vue'
import ChangePasswordDialog from './components/ChangePasswordDialog.vue'
import AppSidebar from './components/layout/AppSidebar.vue'
import UserMenu from './components/layout/UserMenu.vue'
import { useAuth } from './composables/useAuth'
import { storageService } from './services/storage'

const router = useRouter()
const route = useRoute()
const { isAuthenticated, user, logout, fetchUserInfo } = useAuth()

const isSidebarCollapsed = ref(localStorage.getItem('sidebar_collapsed') === 'true')
watch(isSidebarCollapsed, collapsed => localStorage.setItem('sidebar_collapsed', collapsed.toString()))

const showPasswordDialog = ref(false)

const onPasswordChangeSuccess = () => {
  alert('Password changed successfully')
}

const isPublicRoute = computed(() => route.meta.public === true)

// A first authenticated call after login / session restore: an expired
// session logs out right away.
const checkSession = async () => {
  try {
    await storageService.getStorages()
  } catch (err: any) {
    if (err.message.includes('401') || err.message.includes('Unauthorized')) {
      logout()
    }
  }
}

const handleLogout = async () => {
  await logout()
  router.push('/files')
}

watch(isAuthenticated, (authenticated) => {
  if (authenticated) checkSession()
})

onMounted(async () => {
  // Check for a valid session cookie
  if (await fetchUserInfo()) {
    await checkSession()
  }
})
</script>

<template>
  <!-- Public View (no auth required) -->
  <div v-if="isPublicRoute" class="public-view-container">
    <router-view />
  </div>

  <!-- Show login if not authenticated -->
  <Login v-else-if="!isAuthenticated" />

  <!-- Show main app if authenticated -->
  <div v-else class="app-container" :class="{ 'sidebar-collapsed': isSidebarCollapsed }">
    <AppSidebar v-model:collapsed="isSidebarCollapsed" />

    <main class="main-content">
      <header class="top-header">
        <div class="search-bar glass-panel">
          <Search :size="18" />
          <input type="text" placeholder="Search..." />
        </div>

        <div class="header-actions">
          <UserMenu @change-password="showPasswordDialog = true" @logout="handleLogout" />
        </div>
      </header>

      <section class="content-area">
        <router-view v-slot="{ Component }">
          <transition name="fade" mode="out-in">
            <component :is="Component" />
          </transition>
        </router-view>
      </section>
    </main>

    <ChangePasswordDialog
      v-if="showPasswordDialog && user"
      :user-id="user.id"
      :user-name="user.username"
      @close="showPasswordDialog = false"
      @success="onPasswordChangeSuccess"
    />
  </div>
</template>

<style scoped>
.app-container {
  display: grid;
  grid-template-columns: 240px 1fr;
  height: 100vh;
  gap: 16px;
  padding: 16px;
  transition: grid-template-columns 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}

.app-container.sidebar-collapsed {
  grid-template-columns: 80px 1fr;
}

.main-content {
  display: flex;
  flex-direction: column;
  gap: 16px;
  overflow: hidden;
}

.top-header {
  display: flex;
  align-items: center;
  gap: 16px;
}

.search-bar {
  flex: 1;
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 10px 16px;
}

.search-bar input {
  flex: 1;
  background: none;
  border: none;
  color: var(--text-primary);
  outline: none;
}

.search-bar input::placeholder {
  color: var(--text-secondary);
}

.header-actions {
  display: flex;
  align-items: center;
  gap: 12px;
}

.content-area {
  flex: 1;
  overflow-x: hidden;
  overflow-y: auto;
  padding-right: 4px;
  scrollbar-width: none;
}

.content-area::-webkit-scrollbar {
  display: none;
}

/* Route transition */
.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.2s ease;
}

.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}

</style>
