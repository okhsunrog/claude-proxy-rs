<script setup lang="ts">
import { onMounted, computed } from 'vue'
import UsageChart from '../components/UsageChart.vue'
import { periods, categoryColors } from '../utils/usageChart'
import CategoryDistribution from './CategoryDistribution.vue'
import KeyModelTable from './KeyModelTable.vue'
import { useUsageHistory } from '../composables/useUsageHistory'
import { formatCost } from '../utils/format'

const {
  period,
  selectedKeyId,
  selectedKeyName,
  allKeys,
  timeseries,
  byModel,
  byKey,
  byKeyModel,
  isLoading,
  totalCost,
  totalRequests,
  avgCostPerRequest,
  totalInputTokens,
  totalOutputTokens,
  totalCacheReadTokens,
  totalCacheWriteTokens,
  totalTokens,
  fetchAll,
  clearHistory,
  setPeriod,
  setSelectedKey,
} = useUsageHistory()

const ALL_KEYS = '__all__'

const keyOptions = computed(() => [
  { label: 'All keys', value: ALL_KEYS },
  ...allKeys.value.map((k) => ({ label: k.name, value: k.id })),
])

const keySelection = computed({
  get: () => selectedKeyId.value ?? ALL_KEYS,
  set: (v: string) => void setSelectedKey(v === ALL_KEYS ? null : v),
})

function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(2)}M`
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`
  return n.toLocaleString()
}

// Cost breakdown categories
const modelCostCategories = computed(() =>
  byModel.value.map((m, i) => ({
    label: m.model,
    value: m.costMicrodollars,
    color: categoryColors[i % categoryColors.length]!,
  })),
)

const keyCostCategories = computed(() =>
  byKey.value.map((k, i) => ({
    label: k.keyName ?? k.keyId.slice(0, 8),
    value: k.costMicrodollars,
    color: categoryColors[(i + 3) % categoryColors.length]!,
  })),
)

// Token breakdown categories (total tokens per model/key)
const modelTokenCategories = computed(() =>
  byModel.value.map((m, i) => ({
    label: m.model,
    value: m.inputTokens + m.outputTokens + m.cacheReadTokens + m.cacheWriteTokens,
    color: categoryColors[i % categoryColors.length]!,
  })),
)

const keyTokenCategories = computed(() =>
  byKey.value.map((k, i) => ({
    label: k.keyName ?? k.keyId.slice(0, 8),
    value: k.inputTokens + k.outputTokens + k.cacheReadTokens + k.cacheWriteTokens,
    color: categoryColors[(i + 3) % categoryColors.length]!,
  })),
)

const hasData = computed(
  () =>
    timeseries.value.length > 0 ||
    byModel.value.length > 0 ||
    byKey.value.length > 0 ||
    byKeyModel.value.length > 0,
)

onMounted(() => fetchAll())
</script>

<template>
  <div class="space-y-4">
    <!-- Header: period + key selector + clear button -->
    <div class="flex items-center justify-between gap-3 flex-wrap">
      <div class="flex items-center gap-3 flex-wrap">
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
        <USelect
          v-model="keySelection"
          :items="keyOptions"
          value-key="value"
          size="sm"
          icon="i-lucide-key-round"
          aria-label="Filter by API key"
          class="w-56"
        />
      </div>
      <UButton
        v-if="hasData"
        color="error"
        variant="soft"
        size="sm"
        icon="i-lucide-trash-2"
        title="Deletes the full request log, regardless of the selected key"
        @click="clearHistory"
      >
        Clear All History
      </UButton>
    </div>

    <!-- Active key filter -->
    <UAlert
      v-if="selectedKeyId"
      color="primary"
      variant="soft"
      icon="i-lucide-filter"
      :title="`Filtered to key: ${selectedKeyName ?? selectedKeyId}`"
      description="Every chart and breakdown below covers only this key."
      :actions="[
        {
          label: 'Clear filter',
          color: 'neutral',
          variant: 'subtle',
          onClick: () => setSelectedKey(null),
        },
      ]"
    />

    <!-- Summary cards -->
    <div class="grid grid-cols-3 gap-3">
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Total Cost</div>
        <div class="text-xl font-semibold mt-1">{{ formatCost(totalCost) }}</div>
      </UCard>
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Total Requests</div>
        <div class="text-xl font-semibold mt-1">{{ totalRequests.toLocaleString() }}</div>
      </UCard>
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Avg Cost / Request</div>
        <div class="text-xl font-semibold mt-1">{{ formatCost(avgCostPerRequest) }}</div>
      </UCard>
    </div>

    <!-- Token summary cards -->
    <div v-if="totalTokens > 0" class="grid grid-cols-2 sm:grid-cols-4 gap-3">
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Input Tokens</div>
        <div class="text-lg font-semibold mt-1">{{ formatTokens(totalInputTokens) }}</div>
      </UCard>
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Output Tokens</div>
        <div class="text-lg font-semibold mt-1">{{ formatTokens(totalOutputTokens) }}</div>
      </UCard>
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Cache Read</div>
        <div class="text-lg font-semibold mt-1">{{ formatTokens(totalCacheReadTokens) }}</div>
      </UCard>
      <UCard>
        <div class="text-sm text-gray-500 dark:text-gray-400">Cache Write</div>
        <div class="text-lg font-semibold mt-1">{{ formatTokens(totalCacheWriteTokens) }}</div>
      </UCard>
    </div>

    <!-- Empty state -->
    <UAlert
      v-if="!hasData && !isLoading"
      color="neutral"
      title="No usage data"
      description="Usage history will appear here after proxy requests are made."
      icon="i-lucide-chart-area"
    />

    <!-- Area chart: cost over time -->
    <UCard v-if="timeseries.length > 0">
      <template #header>
        <span class="text-sm font-medium">Cost over time</span>
      </template>
      <div style="height: 250px">
        <UsageChart :points="timeseries" :period="period" metric="cost" />
      </div>
    </UCard>

    <!-- Area chart: tokens over time -->
    <UCard v-if="timeseries.length > 0 && totalTokens > 0">
      <template #header>
        <span class="text-sm font-medium">Tokens over time</span>
      </template>
      <div style="height: 250px">
        <UsageChart :points="timeseries" :period="period" metric="tokens" />
      </div>
    </UCard>

    <!-- Breakdown: cost by model + key -->
    <div v-if="hasData" class="grid grid-cols-1 sm:grid-cols-2 gap-4">
      <UCard v-if="modelCostCategories.length > 0">
        <template #header>
          <span class="text-sm font-medium">Cost by model</span>
        </template>
        <CategoryDistribution
          :primary-value="formatCost(totalCost)"
          :categories="modelCostCategories"
          :gap="2"
        />
      </UCard>

      <UCard v-if="!selectedKeyId && keyCostCategories.length > 0">
        <template #header>
          <span class="text-sm font-medium">Cost by key</span>
        </template>
        <CategoryDistribution
          :primary-value="formatCost(totalCost)"
          :categories="keyCostCategories"
          :gap="2"
          :interactive="true"
          :format-value="(v: number) => formatCost(v)"
        />
      </UCard>
    </div>

    <!-- Breakdown: tokens by model + key -->
    <div v-if="hasData && totalTokens > 0" class="grid grid-cols-1 sm:grid-cols-2 gap-4">
      <UCard v-if="modelTokenCategories.length > 0">
        <template #header>
          <span class="text-sm font-medium">Tokens by model</span>
        </template>
        <CategoryDistribution
          :primary-value="formatTokens(totalTokens)"
          :categories="modelTokenCategories"
          :gap="2"
        />
      </UCard>

      <UCard v-if="!selectedKeyId && keyTokenCategories.length > 0">
        <template #header>
          <span class="text-sm font-medium">Tokens by key</span>
        </template>
        <CategoryDistribution
          :primary-value="formatTokens(totalTokens)"
          :categories="keyTokenCategories"
          :gap="2"
          :interactive="true"
          :format-value="(v: number) => formatTokens(v)"
        />
      </UCard>
    </div>

    <!-- Cross-tab: which key used which model, and how much -->
    <UCard v-if="byKeyModel.length > 0">
      <template #header>
        <span class="text-sm font-medium">Usage by key and model</span>
      </template>
      <KeyModelTable :entries="byKeyModel" :format-tokens="formatTokens" />
    </UCard>
  </div>
</template>
