import { ref, computed } from 'vue'
import { client, unwrap } from '../utils/api'
import type { components } from '../api'

export type User = components['schemas']['MeResponse']

const user = ref<User | null>(null)
const isLoading = ref(false)
const error = ref<string | null>(null)

export function useAuth() {
  const isAuthenticated = computed(() => !!user.value)

  const login = async (username: string, password: string): Promise<boolean> => {
    try {
      isLoading.value = true
      error.value = null

      await unwrap(client.POST('/api/user/login', { body: { username, password } }))

      // Fetch user info after successful login
      return await fetchUserInfo()
    } catch (err: any) {
      error.value = err.message || 'An error occurred during login'
      user.value = null
      return false
    } finally {
      isLoading.value = false
    }
  }

  const fetchUserInfo = async (): Promise<boolean> => {
    try {
      const { data, response } = await client.GET('/api/user/me')
      if (!response.ok || !data) {
        // 401 is the expected "not logged in" case; don't log it as an error
        return false
      }
      user.value = data
      return true
    } catch (err: any) {
      console.error('Failed to fetch user info:', err)
      return false
    }
  }

  const logout = async () => {
    try {
      await client.POST('/api/user/logout')
    } catch (err) {
      console.error('Failed to revoke session:', err)
    } finally {
      user.value = null
      error.value = null
    }
  }

  const clearError = () => {
    error.value = null
  }

  return {
    user: computed(() => user.value),
    isAuthenticated,
    isLoading: computed(() => isLoading.value),
    error: computed(() => error.value),
    login,
    logout,
    fetchUserInfo,
    clearError,
  }
}
