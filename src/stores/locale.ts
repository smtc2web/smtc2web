import { defineStore } from 'pinia'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { useConfigStore } from './config'
import { loadLocaleMessages } from '@/i18n'
import { hasTauri, tauriInvoke } from '@/utils'

export const useLocaleStore = defineStore('locale', () => {
  const { locale: i18nLocale } = useI18n({ useScope: 'global' })
  const configStore = useConfigStore()
  
  // 支持的语言列表
  const availableLocales = [
    { code: 'zh-CN', name: '简体中文' },
    { code: 'zh-TW', name: '繁體中文' },
    { code: 'en', name: 'English' },
    { code: 'de-DE', name: 'Deutsch' },
    { code: 'fr-FR', name: 'Français' },
    { code: 'it-IT', name: 'Italiano' },
    { code: 'ja-JP', name: '日本語' },
    { code: 'ko-KR', name: '한국어' },
    { code: 'ko-KP', name: '조선어' },
    { code: 'nl-NL', name: 'Nederlands' },
    { code: 'ru-RU', name: 'Русский' }
  ]
  
  // 当前语言（从配置 store 同步）
  const currentLocale = computed({
    get: () => configStore.config.locale || 'zh-CN',
    set: (value: string) => {
      configStore.config.locale = value
    }
  })
  
  
  // 初始化语言设置
  async function initLocale() {
    // 语言设置已从后端配置加载到 configStore。
    // main.ts 通常已经预加载过当前语言，这里只做兜底应用。
    const targetLocale = currentLocale.value
    try {
      await loadLocaleMessages(targetLocale)
    } catch (e) {
      console.error(`Failed to load locale '${targetLocale}':`, e)
    }

    // 同步设置语言
    i18nLocale.value = targetLocale
    
    // 异步通知后端（不阻塞 UI）
    setTimeout(() => {
      notifyBackend(targetLocale)
    }, 0)
  }
  
  // 设置语言
  async function setLocale(code: string) {
    if (!availableLocales.some(l => l.code === code)) {
      console.warn(`Unsupported locale: ${code}`)
      return
    }

    // 语言包按需加载，加载完成后才切换，避免短暂显示 key。
    try {
      await loadLocaleMessages(code)
    } catch (e) {
      console.error(`Failed to load locale '${code}':`, e)
      return
    }
    
    // 同步更新
    currentLocale.value = code
    i18nLocale.value = code
    
    // 保存配置到后端
    setTimeout(() => {
      configStore.saveConfig()
    }, 0)
    
    // 通知后端（托盘菜单将在下次启动时更新）
    setTimeout(() => {
      notifyBackend(code)
    }, 0)
  }
  
  async function notifyBackend(code: string) {
    try {
      if (hasTauri()) {
        await tauriInvoke('set_locale', { locale: code })
      }
    } catch (e) {
      console.error('Failed to notify backend of locale change:', e)
    }
  }
  
  return {
    availableLocales,
    currentLocale,

    initLocale,
    setLocale
  }
})
