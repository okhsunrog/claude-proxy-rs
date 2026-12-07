<script setup lang="ts">
import { ref, onMounted, computed } from 'vue'
import UsageChart from '../components/UsageChart.vue'
import { periods, categoryColors } from '../utils/usageChart'
import { useUserUsage } from '../composables/useUserUsage'
import UsageStats from '../components/UsageStats.vue'
import CategoryDistribution from '../components/CategoryDistribution.vue'
import { formatCost, formatTokenCount } from '../utils/format'

const {
  token,
  isAuthenticated,
  usage,
  timeseries,
  byModel,
  period,
  isLoading,
  error,
  saveToken,
  clearToken,
  fetchAll,
  setPeriod,
} = useUserUsage()

const tokenInput = ref('')
const activeTab = ref<'cost' | 'tokens'>('cost')

onMounted(async () => {
  if (isAuthenticated.value) await fetchAll()
})

async function submitToken() {
  if (!tokenInput.value.trim()) return
  saveToken(tokenInput.value)
  tokenInput.value = ''
  await fetchAll()
}

// Usage stats shape expected by UsageStats component
const keyUsage = computed(() => {
  if (!usage.value) return undefined
  return { limits: usage.value.limits, usage: usage.value.usage }
})

const windowTokens = computed(() => usage.value?.usage.tokenCounts)

const points = computed(() => timeseries.value?.points ?? [])

const totalCost = computed(() => points.value.reduce((s, p) => s + p.costMicrodollars, 0))

const totalTokens = computed(() =>
  points.value.reduce(
    (s, p) => s + p.inputTokens + p.outputTokens + p.cacheReadTokens + p.cacheWriteTokens,
    0,
  ),
)

const modelCategories = computed(() =>
  (byModel.value?.models ?? []).map((m, i) => ({
    label: m.model,
    value: m.costMicrodollars,
    color: categoryColors[i % categoryColors.length]!,
  })),
)

const modelTokenCategories = computed(() =>
  (byModel.value?.models ?? []).map((m, i) => ({
    label: m.model,
    value: m.inputTokens + m.outputTokens + m.cacheReadTokens + m.cacheWriteTokens,
    color: categoryColors[i % categoryColors.length]!,
  })),
)

const hasHistory = computed(() => points.value.some((p) => p.requestCount > 0))
</script>

<template>
  <div class="min-h-screen bg-background">
    <div class="max-w-4xl mx-auto px-4 py-8 space-y-6">
      <!-- Header -->
      <div class="flex items-center justify-between">
        <div>
          <h1 class="text-2xl font-bold">My Usage</h1>
          <p v-if="usage" class="text-sm text-muted mt-0.5">{{ usage.keyName }}</p>
        </div>
        <UButton
          v-if="isAuthenticated"
          color="neutral"
          variant="ghost"
          size="sm"
          icon="i-lucide-log-out"
          @click="clearToken"
        >
          Change key
        </UButton>
      </div>

      <!-- Token entry form -->
      <UCard v-if="!isAuthenticated">
        <div class="space-y-4">
          <div>
            <h2 class="text-lg font-semibold">Enter your API key</h2>
            <p class="text-sm text-muted mt-1">
              Your key will be saved in browser storage and never sent to any server except this
              proxy.
            </p>
          </div>
          <form class="flex gap-2" @submit.prevent="submitToken">
            <UInput
              v-model="tokenInput"
              class="flex-1 font-mono"
              placeholder="sk-proxy-..."
              aria-label="API key"
              type="password"
              autofocus
            />
            <UButton type="submit" :disabled="!tokenInput.trim()"> Connect </UButton>
          </form>
          <UAlert v-if="error" color="error" icon="i-lucide-circle-x" :title="error" />
        </div>
      </UCard>

      <!-- Dashboard -->
      <template v-else>
        <UAlert v-if="error" color="error" icon="i-lucide-circle-x" :title="error" />

        <!-- Usage limits / counters -->
        <UCard>
          <template #header>
            <div class="flex items-center justify-between">
              <span class="text-sm font-medium">Usage &amp; limits</span>
              <UButton
                size="xs"
                variant="ghost"
                icon="i-lucide-refresh-cw"
                aria-label="Refresh usage"
                :loading="isLoading"
                @click="fetchAll"
              />
            </div>
          </template>
          <UsageStats :usage="keyUsage" />
          <!-- Token counts per window -->
          <div v-if="windowTokens && windowTokens.total > 0" class="grid grid-cols-3 gap-3 mt-3">
            <div
              v-for="item in [
                { label: '5-Hour tokens', value: windowTokens.fiveHour },
                { label: 'Weekly tokens', value: windowTokens.weekly },
                { label: 'Total tokens', value: windowTokens.total },
              ]"
              :key="item.label"
              class="rounded-lg bg-elevated p-3"
            >
              <div class="text-xs text-muted uppercase">{{ item.label }}</div>
              <div class="text-lg font-semibold mt-1">{{ formatTokenCount(item.value) }}</div>
            </div>
          </div>
        </UCard>

        <!-- Period selector -->
        <div class="flex items-center gap-1">
          <UButton
            v-for="p in periods"
            :key="p.value"
            :color="period === p.value ? 'primary' : 'neutral'"
            :variant="period === p.value ? 'solid' : 'ghost'"
            size="sm"
            :loading="isLoading && period === p.value"
            @click="setPeriod(p.value)"
          >
            {{ p.label }}
          </UButton>
        </div>

        <!-- Empty state -->
        <UAlert
          v-if="!isLoading && !hasHistory"
          color="neutral"
          icon="i-lucide-chart-area"
          title="No usage history"
          description="History will appear here once you've made requests through the proxy."
        />

        <!-- Tabbed charts + breakdown -->
        <template v-if="hasHistory">
          <UTabs
            :items="[
              { label: 'Cost', value: 'cost' },
              { label: 'Tokens', value: 'tokens' },
            ]"
            :model-value="activeTab"
            @update:model-value="(v) => (activeTab = v as 'cost' | 'tokens')"
          />

          <!-- Cost tab -->
          <template v-if="activeTab === 'cost'">
            <UCard>
              <template #header><span class="text-sm font-medium">Cost over time</span></template>
              <div style="height: 220px">
                <UsageChart :points="points" :period="period" metric="cost" />
              </div>
            </UCard>
            <UCard v-if="modelCategories.length > 0">
              <template #header><span class="text-sm font-medium">Cost by model</span></template>
              <CategoryDistribution
                :primary-value="formatCost(totalCost)"
                :categories="modelCategories"
                :gap="2"
              />
            </UCard>
          </template>

          <!-- Tokens tab -->
          <template v-if="activeTab === 'tokens'">
            <UCard>
              <template #header><span class="text-sm font-medium">Tokens over time</span></template>
              <div style="height: 220px">
                <UsageChart :points="points" :period="period" metric="tokens" />
              </div>
            </UCard>
            <UCard v-if="modelTokenCategories.length > 0">
              <template #header><span class="text-sm font-medium">Tokens by model</span></template>
              <CategoryDistribution
                :primary-value="formatTokenCount(totalTokens)"
                :categories="modelTokenCategories"
                :gap="2"
                :format-value="(v: number) => formatTokenCount(v)"
              />
            </UCard>
          </template>
        </template>
      </template>
    </div>
  </div>
</template>
