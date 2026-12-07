<template>
  <div
    class="lyric-window"
    :class="[lyricSetting.theme, { lyric_lock: lyricSetting.isLock }]"
    @mousedown="handleMouseDown"
  >
    <div class="drag-overlay"></div>
    <!-- 顶部控制栏 -->
    <div class="control-bar">
      <div class="font-size-controls">
        <n-button-group>
          <div class="control-button" @click="decreaseFontSize">
            <i class="ri-subtract-line"></i>
          </div>
          <div class="control-button" @click="increaseFontSize">
            <i class="ri-add-line"></i>
          </div>
        </n-button-group>
        <div>{{ staticData.playMusic.name }}</div>
      </div>
      <!-- 添加播放控制按钮 -->
      <div class="play-controls">
        <div class="control-button" @click="handlePrev">
          <i class="ri-skip-back-fill"></i>
        </div>
        <div class="control-button play-button" @click="handlePlayPause">
          <i :class="dynamicData.isPlay ? 'ri-pause-fill' : 'ri-play-fill'"></i>
        </div>
        <div class="control-button" @click="handleNext">
          <i class="ri-skip-forward-fill"></i>
        </div>
      </div>
      <div class="control-buttons">
        <div class="control-button" @click="checkTheme">
          <i v-if="lyricSetting.theme === 'light'" class="ri-sun-line"></i>
          <i v-else class="ri-moon-line"></i>
        </div>
        <div
          class="control-button theme-color-button"
          :class="{ active: showThemeColorPanel }"
          @click="toggleThemeColorPanel"
        >
          <i class="ri-palette-line"></i>
        </div>
        <!-- <div class="control-button" @click="handleTop">
          <i class="ri-pushpin-line" :class="{ active: lyricSetting.isTop }"></i>
        </div> -->
        <!-- 翻译开关按钮（仅当歌词有翻译时显示） -->
        <div
          v-if="hasTranslation"
          class="control-button"
          :title="showTranslation ? '隐藏翻译' : '显示翻译'"
          @click="lyricSetting.showTranslation = !lyricSetting.showTranslation"
        >
          <i class="ri-translate-2" :class="{ active: showTranslation }"></i>
        </div>

        <!-- 显示模式切换按钮（scroll → single → double → scroll 循环） -->
        <div
          class="control-button"
          :title="
            displayMode === 'scroll'
              ? '滚动模式'
              : displayMode === 'single'
                ? '单行模式'
                : '双行模式'
          "
          @click="cycleDisplayMode"
        >
          <i
            :class="{
              'ri-align-justify': displayMode === 'scroll',
              'ri-subtract-line': displayMode === 'single',
              'ri-layout-row-line': displayMode === 'double'
            }"
          ></i>
        </div>

        <button
          id="lyric-lock"
          type="button"
          class="control-button"
          :title="lyricSetting.isLock ? '解锁后可拖动歌词；也可右键托盘图标解锁' : '锁定桌面歌词'"
          :aria-label="lyricSetting.isLock ? '解锁桌面歌词' : '锁定桌面歌词'"
          :aria-pressed="lyricSetting.isLock"
          @click="handleLock"
        >
          <i v-if="lyricSetting.isLock" class="ri-lock-line" aria-hidden="true"></i>
          <i v-else class="ri-lock-unlock-line" aria-hidden="true"></i>
        </button>
        <div class="control-button" @click="handleClose">
          <i class="ri-close-line"></i>
        </div>
      </div>
    </div>

    <!-- 主题色选择面板 -->
    <theme-color-panel
      :visible="showThemeColorPanel"
      :current-color="currentHighlightColor"
      :theme="lyricSetting.theme"
      @color-change="handleColorChange"
      @close="handleThemeColorPanelClose"
    />

    <!-- 歌词显示区域 -->
    <div ref="containerRef" class="lyric-container">
      <!-- ① 滚动模式（默认） -->
      <div v-if="displayMode === 'scroll'" class="lyric-scroll">
        <div class="lyric-wrapper" :style="wrapperStyle">
          <template v-if="staticData.lrcArray?.length > 0">
            <div
              v-for="(line, index) in staticData.lrcArray"
              :key="index"
              class="lyric-line"
              :style="getDynamicLineStyle(line, showTranslation)"
              :class="{
                'lyric-line-current': index === currentIndex,
                'lyric-line-passed': index < currentIndex,
                'lyric-line-next': index === currentIndex + 1
              }"
            >
              <div class="lyric-text" :style="{ fontSize: `${fontSize}px` }">
                <div
                  v-if="line.hasWordByWord && line.words && line.words.length > 0"
                  class="word-by-word-lyric"
                >
                  <template v-for="(word, wordIndex) in line.words" :key="wordIndex">
                    <span class="lyric-word" :style="getWordStyle(index, wordIndex, word)">
                      {{ word.text }} </span
                    ><span v-if="word.space" class="lyric-word">&nbsp;</span>
                  </template>
                </div>
                <span v-else class="lyric-text-inner" :style="getLyricStyle(index)">
                  {{ line.text || '' }}
                </span>
              </div>
              <!-- ★ 翻译行：加入 showTranslation 控制 -->
              <div
                v-if="showTranslation && line.trText"
                class="lyric-translation"
                :style="{ fontSize: `${fontSize * 0.6}px` }"
              >
                {{ line.trText }}
              </div>
            </div>
          </template>
          <div v-else class="lyric-empty">无歌词</div>
        </div>
      </div>

      <!-- ② 单行模式 -->
      <div v-else-if="displayMode === 'single'" class="lyric-single-mode">
        <template v-if="staticData.lrcArray?.length > 0">
          <div class="lyric-line lyric-line-current">
            <div class="lyric-text" :style="{ fontSize: `${fontSize}px` }">
              <div
                v-if="
                  staticData.lrcArray[currentIndex] != null &&
                  staticData.lrcArray[currentIndex].hasWordByWord &&
                  (staticData.lrcArray[currentIndex].words?.length ?? 0) > 0
                "
                class="word-by-word-lyric"
              >
                <template
                  v-for="(word, wordIndex) in staticData.lrcArray[currentIndex]!.words"
                  :key="wordIndex"
                >
                  <span class="lyric-word" :style="getWordStyle(currentIndex, wordIndex, word)">
                    {{ word.text }} </span
                  ><span v-if="word.space" class="lyric-word">&nbsp;</span>
                </template>
              </div>
              <span v-else class="lyric-text-inner" :style="getLyricStyle(currentIndex)">
                {{ staticData.lrcArray[currentIndex]?.text || '' }}
              </span>
            </div>
            <div
              v-if="showTranslation && staticData.lrcArray[currentIndex]?.trText"
              class="lyric-translation"
              :style="{ fontSize: `${fontSize * 0.6}px` }"
            >
              {{ staticData.lrcArray[currentIndex]?.trText }}
            </div>
          </div>
        </template>
        <div v-else class="lyric-empty">无歌词</div>
      </div>

      <!-- ③ 双行模式（固定分组，每 2 行为一组） -->
      <div v-else class="lyric-double-mode" :class="{ 'group-fade': isGroupTransitioning }">
        <template v-if="staticData.lrcArray?.length > 0">
          <!-- currentGroupLines 最多 2 条，最后一组只有 1 行时自动只显示 1 行 -->
          <div
            v-for="line in currentGroupLines"
            :key="line.index"
            class="lyric-line"
            :class="{ 'lyric-line-current': line.index === currentIndex }"
          >
            <div class="lyric-text" :style="{ fontSize: `${fontSize}px` }">
              <div
                v-if="line.hasWordByWord && line.words && line.words.length > 0"
                class="word-by-word-lyric"
              >
                <template v-for="(word, wordIndex) in line.words" :key="wordIndex">
                  <span class="lyric-word" :style="getWordStyle(line.index, wordIndex, word)">
                    {{ word.text }} </span
                  ><span v-if="word.space" class="lyric-word">&nbsp;</span>
                </template>
              </div>
              <span v-else class="lyric-text-inner" :style="getLyricStyle(line.index)">
                {{ line.text || '' }}
              </span>
            </div>
            <div
              v-if="showTranslation && line.trText"
              class="lyric-translation"
              :style="{ fontSize: `${fontSize * 0.6}px` }"
            >
              {{ line.trText }}
            </div>
          </div>
        </template>
        <div v-else class="lyric-empty">无歌词</div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';

import ThemeColorPanel from '@/components/lyric/ThemeColorPanel.vue';
import { ILyricText, SongResult } from '@/types/music';
import {
  getCurrentLyricThemeColor,
  loadLyricThemeColor,
  saveLyricThemeColor,
  validateColor
} from '@/utils/linearColor';

defineOptions({
  name: 'Lyric'
});
const windowData = window as any;
const containerRef = ref<HTMLElement | null>(null);
const containerHeight = ref(0);
const lineHeight = ref(60);
const currentIndex = ref(0);
// 字体大小控制
const fontSize = ref(24); // 默认字体大小
const fontSizeStep = 2; // 每次整的步长
const animationFrameId = ref<number | null>(null);
const lastUpdateTime = ref(performance.now());

// 静态数据
const staticData = ref<{
  lrcArray: Array<{
    text: string;
    trText: string;
    words?: Array<{ text: string; startTime: number; duration: number; space?: boolean }>;
    hasWordByWord?: boolean;
    startTime?: number;
    duration?: number;
  }>;
  lrcTimeArray: number[];
  allTime: number;
  playMusic: SongResult;
}>({
  lrcArray: [],
  lrcTimeArray: [],
  allTime: 0,
  playMusic: {} as SongResult
});

// 动态数据
const dynamicData = ref({
  nowTime: 0,
  startCurrentTime: 0,
  nextTime: 0,
  isPlay: true
});

// 安全加载歌词设置
const loadLyricSettings = () => {
  try {
    const stored = localStorage.getItem('lyricData');
    if (stored) {
      const parsed = JSON.parse(stored);

      // 验证 highlightColor 字段
      let validatedHighlightColor = parsed.highlightColor;
      if (validatedHighlightColor && !validateColor(validatedHighlightColor)) {
        console.warn('Invalid stored highlight color, removing it');
        validatedHighlightColor = undefined;
      }

      // 确保所有必需字段存在并有效
      return {
        isTop: parsed.isTop ?? false,
        theme: parsed.theme === 'light' || parsed.theme === 'dark' ? parsed.theme : 'dark',
        isLock: parsed.isLock ?? false,
        highlightColor: validatedHighlightColor,
        showTranslation: parsed.showTranslation ?? true,
        displayMode: (['scroll', 'single', 'double'].includes(parsed.displayMode)
          ? parsed.displayMode
          : 'scroll') as 'scroll' | 'single' | 'double'
      };
    }
  } catch (error) {
    console.error('Failed to load lyric settings:', error);
  }

  // 返回默认设置
  return {
    isTop: false,
    theme: 'dark' as 'light' | 'dark',
    isLock: false,
    highlightColor: undefined as string | undefined,
    showTranslation: true,
    displayMode: 'scroll' as 'scroll' | 'single' | 'double'
  };
};

const lyricSetting = ref(loadLyricSettings());

// 是否有翻译（控制翻译按钮是否显示）
const hasTranslation = computed(() => staticData.value.lrcArray.some((line) => line.trText));

// 双行模式：当前组索引（每 2 行为一组）
const currentGroupIndex = computed(() => Math.floor(currentIndex.value / 2));

// 双行模式：当前组的行数据（带原始索引）
// 注：slice 在越界时自动截断，最后一组只有 1 行时安全返回长度为 1 的数组
const currentGroupLines = computed(() => {
  const start = currentGroupIndex.value * 2;
  return staticData.value.lrcArray
    .slice(start, start + 2)
    .map((line, i) => ({ ...line, index: start + i }));
});

// 双行模式过渡动画状态
const isGroupTransitioning = ref(false);

// displayMode 和 showTranslation 的快捷 computed，template 中更简洁
const displayMode = computed(() => lyricSetting.value.displayMode);
const showTranslation = computed(() => lyricSetting.value.showTranslation);

// 主题色相关状态
const showThemeColorPanel = ref(false);
const currentHighlightColor = ref('#1db954');

// 上报解锁按钮的窗口内位置：锁定时窗口整体鼠标穿透、渲染层收不到任何鼠标事件，
// 由 Rust 轮询光标是否进入热区，进入时临时关闭穿透，点锁图标才能解锁。
const reportLockZone = () => {
  const lockButton = document.getElementById('lyric-lock');
  if (!lockButton) return;
  const rect = lockButton.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return;
  windowData.electron.ipcRenderer.send('lyric-lock-zone', {
    left: rect.left,
    top: rect.top,
    width: rect.width,
    height: rect.height
  });
};

// 锁定后窗口宽度变化会让右上角的解锁按钮移位，重新上报热区
const handleWindowResize = () => {
  if (lyricSetting.value.isLock) {
    reportLockZone();
  }
};

const handleLockChanged = (_event: unknown, locked: boolean) => {
  lyricSetting.value.isLock = locked;
};

// 监听锁定状态变化
watch(
  () => lyricSetting.value.isLock,
  (newLock: boolean) => {
    if (newLock) {
      // 锁定时自动关闭主题色面板
      showThemeColorPanel.value = false;
    }
    // 穿透状态交给 Rust 轮询：锁定后渲染层收不到鼠标事件，不能再由页面自己切换
    windowData.electron.ipcRenderer.send('lyric-lock-state', newLock);
    if (newLock) {
      // 等控制栏切换成锁定布局（解锁按钮绝对定位）后再上报按钮位置
      void nextTick(reportLockZone);
    }
  }
);

onMounted(() => {
  if (lyricSetting.value.isLock) {
    // 锁定状态是持久化的：重启后要让 Rust 恢复穿透，并重新上报解锁按钮位置
    reportLockZone();
    windowData.electron.ipcRenderer.send('lyric-lock-state', true);
  }
});

// 计算歌词滚动位置
const wrapperStyle = computed(() => {
  // 非 scroll 模式不渲染 .lyric-wrapper，提前返回空对象避免无效计算
  if (displayMode.value !== 'scroll') {
    return {};
  }

  if (!containerHeight.value) {
    return {
      transform: 'translateY(0)',
      transition: 'none'
    };
  }

  // 计算容器中心点
  const containerCenter = containerHeight.value / 2;

  // 计算每行的实际高度
  const getLineHeight = (line: { text: string; trText: string }) => {
    const baseHeight = lineHeight.value;
    if (showTranslation.value && line.trText) {
      // 新增 showTranslation.value 判断
      const extraHeight = Math.round(fontSize.value * 0.6 * 1.4);
      return baseHeight + extraHeight;
    }
    return baseHeight;
  };

  // 计算当前行之前所有行的累积高度
  let accumulatedHeight = containerHeight.value * 0.2; // 顶部padding
  for (let i = 0; i < currentIndex.value; i++) {
    if (i < staticData.value.lrcArray.length) {
      accumulatedHeight += getLineHeight(staticData.value.lrcArray[i]);
    } else {
      accumulatedHeight += lineHeight.value;
    }
  }

  // 加上当前行的一半高度，使其居中
  const currentLineHeight =
    currentIndex.value < staticData.value.lrcArray.length
      ? getLineHeight(staticData.value.lrcArray[currentIndex.value])
      : lineHeight.value;
  accumulatedHeight += currentLineHeight;

  // 计算偏移量，使当前行居中
  const targetOffset = containerCenter - accumulatedHeight;

  // 计算内容总高度（包含padding）
  let contentHeight = containerHeight.value * 0.4; // 上下padding总和
  for (const line of staticData.value.lrcArray) {
    contentHeight += getLineHeight(line);
  }

  // 计算最小和最大偏移量
  const minOffset = -(contentHeight - containerHeight.value);
  const maxOffset = 0;

  // 限制偏移量在合理范围内
  const finalOffset = Math.min(maxOffset, Math.max(minOffset, targetOffset));

  return {
    transform: `translateY(${finalOffset}px)`,
    transition: 'transform 0.3s cubic-bezier(0.4, 0, 0.2, 1)'
  };
});

// 新增：根据是否有翻译文本动态计算每行的样式
const getDynamicLineStyle = (line: { text: string; trText: string }, withTranslation = true) => {
  const defaultHeight = lineHeight.value;
  if (withTranslation && line.trText) {
    const extraHeight = Math.round(fontSize.value * 0.6 * 1.4);
    return { height: `${defaultHeight + extraHeight}px` };
  }
  return { height: `${defaultHeight}px` };
};

// 更新容器高度和行高
const updateContainerHeight = () => {
  if (!containerRef.value) return;

  // 更新容器高度
  containerHeight.value = containerRef.value.clientHeight;

  // 计算基础行高(字体大小的2.5倍)
  const baseLineHeight = fontSize.value * 2.5;

  // 计算最大允许行高(容器高度的1/4)
  const maxAllowedHeight = containerHeight.value / 3;

  // 设置行高(不小于40px,不大于最大允许高度)
  lineHeight.value = Math.min(maxAllowedHeight, Math.max(40, baseLineHeight));
};

// 处理字体大小变化
const handleFontSizeChange = async () => {
  // 先保存字体大小
  saveFontSize();

  // 更新容器高度和行高
  updateContainerHeight();
};

// 增加字体大小
const increaseFontSize = async () => {
  if (fontSize.value < 48) {
    fontSize.value += fontSizeStep;
    await handleFontSizeChange();
  }
};

// 减小字体大小
const decreaseFontSize = async () => {
  if (fontSize.value > 12) {
    fontSize.value -= fontSizeStep;
    await handleFontSizeChange();
  }
};

// 保存字体大小到本地存储
const saveFontSize = () => {
  localStorage.setItem('lyricFontSize', fontSize.value.toString());
};

// 监听容器大小变化
// 清理必须注册在 setup 顶层：在 onMounted 回调里注册 onUnmounted 不会生效，ResizeObserver 无法断开
const resizeObserver = new ResizeObserver(() => {
  updateContainerHeight();
});

onMounted(() => {
  if (containerRef.value) {
    resizeObserver.observe(containerRef.value);
  }
});

onUnmounted(() => {
  resizeObserver.disconnect();
});
// 实际播放时间
const actualTime = ref(0);

// 计算当前行的进度（从本地 lrcTimeArray 取时间，避免依赖 IPC 传入的 startCurrentTime/nextTime）
// 注意：lrcTimeArray 单位为毫秒（来自 yrcParser），actualTime 单位为秒，需要 * 1000 对齐
const currentProgress = computed(() => {
  const times = staticData.value.lrcTimeArray;
  const idx = currentIndex.value;
  const startTimeMs = times[idx];
  const endTimeMs = times[idx + 1];
  // 使用严格判断，避免 startTimeMs=0 时被误判为无效
  if (startTimeMs === undefined || endTimeMs === undefined || endTimeMs <= startTimeMs) return 0;

  const currentTimeMs = actualTime.value * 1000; // seconds → ms，与 lrcTimeArray 单位对齐
  const elapsed = currentTimeMs - startTimeMs;
  const duration = endTimeMs - startTimeMs;
  return Math.min(Math.max(elapsed / duration, 0), 1);
});

// 获取歌词样式
const getLyricStyle = (index: number) => {
  if (index !== currentIndex.value) return {};

  const progress = currentProgress.value * 100;

  // 使用更清晰的渐变实现
  return {
    background: `linear-gradient(to right, var(--highlight-color) ${progress}%, var(--text-color) ${progress}%)`,
    WebkitBackgroundClip: 'text',
    WebkitTextFillColor: 'transparent',
    // 优化字体渲染，减少发虚
    textRendering: 'optimizeLegibility' as const,
    WebkitFontSmoothing: 'antialiased' as const,
    MozOsxFontSmoothing: 'grayscale' as const,
    // 使用 transform 而不是直接的 transition 来提高性能
    transform: 'translateZ(0)', // 启用硬件加速
    backfaceVisibility: 'hidden' as const, // 减少渲染问题
    transition: 'background 0.1s linear'
  };
};

// 逐字歌词样式函数
const getWordStyle = (
  lineIndex: number,
  _wordIndex: number,
  word: { text: string; startTime: number; duration: number }
) => {
  // 如果不是当前行，返回普通样式
  if (lineIndex !== currentIndex.value) {
    return {
      color: 'var(--text-color)',
      transition: 'color 0.3s ease',
      backgroundImage: 'none',
      WebkitTextFillColor: 'initial'
    };
  }

  // 当前行的逐字效果
  const currentTime = actualTime.value * 1000; // 转换为毫秒

  // 直接使用绝对时间比较
  const wordStartTime = word.startTime; // 单词开始的绝对时间（毫秒）
  const wordEndTime = word.startTime + word.duration;

  if (currentTime >= wordStartTime && currentTime < wordEndTime) {
    // 当前正在播放的单词 - 使用渐变进度效果
    const progress = Math.min((currentTime - wordStartTime) / word.duration, 1);
    const progressPercent = Math.round(progress * 100);

    return {
      backgroundImage: `linear-gradient(to right, var(--highlight-color) 0%, var(--highlight-color) ${progressPercent}%, var(--text-color) ${progressPercent}%, var(--text-color) 100%)`,
      backgroundClip: 'text',
      WebkitBackgroundClip: 'text',
      WebkitTextFillColor: 'transparent',
      transition: 'all 0.1s ease'
    };
  } else if (currentTime >= wordEndTime) {
    // 已经播放过的单词 - 纯色显示
    return {
      color: 'var(--highlight-color)',
      WebkitTextFillColor: 'initial',
      transition: 'none'
    };
  } else {
    // 还未播放的单词 - 普通状态
    return {
      color: 'var(--text-color)',
      WebkitTextFillColor: 'initial',
      transition: 'none'
    };
  }
};

// 时间偏移量（毫秒）
const TIME_OFFSET = 400;

// 更新动画
const updateProgress = () => {
  if (!dynamicData.value.isPlay) {
    if (animationFrameId.value) {
      cancelAnimationFrame(animationFrameId.value);
      animationFrameId.value = null;
    }
    return;
  }

  // 计算实际时间，添加偏移量
  const timeDiff = (performance.now() - lastUpdateTime.value) / 1000;
  actualTime.value = dynamicData.value.nowTime + timeDiff * kernelRate + TIME_OFFSET / 1000;
  if (canPollKernel) syncIndexFromKernelTime(dynamicData.value.nowTime + timeDiff * kernelRate);

  // 继续动画
  animationFrameId.value = requestAnimationFrame(updateProgress);
};

// 记录上次更新时间

// 监听据更新
watch(
  () => dynamicData.value,
  (newData: any) => {
    // 更新最后更新时间
    lastUpdateTime.value = performance.now();

    // 更新实际时间，包含偏移量
    actualTime.value = newData.nowTime + TIME_OFFSET / 1000;

    // 如果正在播放且没有动画，启动动画
    if (newData.isPlay && !animationFrameId.value) {
      updateProgress();
    }
  },
  { deep: true }
);

// 监听播放状态变化
watch(
  () => dynamicData.value.isPlay,
  (isPlaying: boolean) => {
    if (isPlaying) {
      lastUpdateTime.value = performance.now();
      updateProgress();
    } else if (animationFrameId.value) {
      cancelAnimationFrame(animationFrameId.value);
      animationFrameId.value = null;
    }
  }
);

// ===== AMP-PATCH: 歌词窗自己跟内核进度 =====
// 上游是主窗口定时把 nowTime/nowIndex 推过来（MusicHook 的 sendLyricToWin）；主窗口在
// 后台策略下会被销毁，那时歌词窗就冻住。这里订阅 audio:event，初次查询 audio_status，
// 把 positionSecs 当作唯一时间基准；主窗口只推歌词文本与歌曲信息（内核里没有歌词）。
// 内核停播时冻结已有位置；非 Tauri 环境沿用主窗口推送的时间。
const tauriInternals: any = (window as any).__TAURI_INTERNALS__;
const canPollKernel = !!(tauriInternals && typeof tauriInternals.invoke === 'function');

/** 用内核秒数算当前歌词行。
 *
 * AMP-PATCH: 上游 `lrcTimeArray` 存的是**秒**（`MusicHook.getLrcIndex` 直接拿播放秒数比），
 * 这里之前固定按毫秒 `* 1000` 换算，导致内核时间一进播放就大于所有行时间，
 * `currentIndex` 焊死在最后一行 —— 表现就是歌词窗不滚动。现在按秒比较，只有数据明显
 * 是毫秒口径时才换算。
 */
const syncIndexFromKernelTime = (timeSecs: number) => {
  const times = staticData.value.lrcTimeArray;
  if (!times || times.length === 0) return;
  const lastTime = times[times.length - 1] || 0;
  const allTime = staticData.value.allTime || 0;
  const looksLikeMilliseconds = lastTime > 1000 && allTime > 0 && lastTime > allTime * 1.5;
  const time = looksLikeMilliseconds ? timeSecs * 1000 : timeSecs;
  let index = 0;
  for (let i = 0; i < times.length; i += 1) {
    if (times[i] <= time) index = i;
    else break;
  }
  if (index !== currentIndex.value) currentIndex.value = index;
};

let kernelUnlisten: UnlistenFn | null = null;
let kernelSyncStopped = false;
let kernelRate = 1;
/** 最近一次内核进度（秒）；收到新歌词时用它立刻重算当前行。 */
let lastKernelTime = 0;

const applyKernelStatus = (status: any) => {
  if (!status || typeof status.positionSecs !== 'number') return;
  // state 事件不含 url；停止、播完后调整音量都会发出零进度，保留歌词原来的位置。
  if (status.playing !== true && status.paused !== true && status.recoveringOutput !== true) {
    dynamicData.value = { ...dynamicData.value, isPlay: false };
    return;
  }
  lastKernelTime = status.positionSecs;
  if (typeof status.rate === 'number') kernelRate = status.rate;
  dynamicData.value = {
    ...dynamicData.value,
    nowTime: status.positionSecs,
    isPlay: status.playing === true && status.paused !== true
  };
  if (typeof status.durationSecs === 'number' && status.durationSecs > 0) {
    staticData.value.allTime = status.durationSecs;
  }
  syncIndexFromKernelTime(status.positionSecs);
};

const pollKernelStatus = async () => {
  try {
    const status = await tauriInternals.invoke('audio_status');
    // 先订阅再查快照，补齐订阅之前的状态。
    if (status) applyKernelStatus(status);
  } catch {
    // 内核短暂不可用（切歌时重建解码链）就跳过这一拍
  }
};

const startKernelSync = async () => {
  if (!canPollKernel || kernelUnlisten) return;
  kernelSyncStopped = false;
  const unlisten = await listen<any>('audio:event', ({ payload }) => {
    if (payload.type === 'progress' || payload.type === 'state') applyKernelStatus(payload);
    if (payload.type === 'end' || payload.type === 'error') {
      dynamicData.value = { ...dynamicData.value, isPlay: false };
    }
  });
  if (kernelSyncStopped) { unlisten(); return; }
  kernelUnlisten = unlisten;
  await pollKernelStatus();
};

// 只放在开发构建里：排障时临时看歌词窗内部状态（定位「歌词一直滚动」这类问题）。
if (import.meta.env.DEV) {
  (window as any).__lyricDebug = () => ({
    index: currentIndex.value,
    times: staticData.value.lrcTimeArray?.length ?? 0,
    lines: staticData.value.lrcArray?.length ?? 0,
    now: dynamicData.value.nowTime,
    actual: actualTime.value,
    play: dynamicData.value.isPlay,
    mode: displayMode.value,
    height: containerHeight.value,
    lastKernelTime,
    // 主界面不在时歌词窗自行取词的状态：谁推过、自己取过哪首、内核当前是哪首。
    song: songKey(staticData.value.playMusic),
    kernelSong: songKey(kernelSong),
    hostLyricSongId,
    selfLoadedSongId
  });
}

const stopKernelSync = () => {
  kernelSyncStopped = true;
  kernelUnlisten?.();
  kernelUnlisten = null;
};

// ===== AMP-PATCH: 主界面不在时歌词窗自己取歌词 =====
// 歌词文本一直由主界面推来（MusicHook.sendLyricToWin）。后台 `destroy` 策略会销毁界面、
// `suspend` 策略会冻结界面，两种情况都没有发送方：托盘新开的歌词窗是空的，后台切歌后
// 歌词窗停在上首。这里按内核当前歌曲自己取一份（与主窗口共用同一套解析），主界面可用
// 时不动——它推的歌词带译文与修正，更准。
const SELF_LOAD_DELAY = 800;
const SONG_POLL_INTERVAL = 1000;
/** 取歌词失败后的重试间隔：别每秒打一次接口。 */
const SELF_RETRY_DELAY = 5000;
/** 主界面推送过歌词的歌曲 id：优先用它的数据。 */
let hostLyricSongId = '';
/** 已自行取过歌词的歌曲 id；取失败也记，避免同一首歌反复请求接口。 */
let selfLoadedSongId = '';
/** 正在取的歌曲 id：快速切歌时防止同一首并发取两次。 */
let selfLoadingSongId = '';
let selfLoadGeneration = 0;
/** 下一次允许重试取歌词的时间戳（网络失败才用得到）。 */
let selfRetryAt = 0;
/** 最近一次知道的当前歌曲：先用建窗时的内核快照，之后靠轮询更新。 */
let kernelSong: any = (window as any).__AMP_BOOTSTRAP__?.nowPlaying || null;
let kernelSongTimer: number | null = null;
let startupSelfLoadTimer: number | null = null;

const songKey = (song: any): string =>
  song && song.id !== undefined && song.id !== null ? String(song.id) : '';

/** 按歌曲 id 自己取歌词并写进 staticData。 */
const selfLoadLyric = async (song: any) => {
  const key = songKey(song);
  if (
    !key ||
    key === hostLyricSongId ||
    key === selfLoadingSongId ||
    key === selfLoadedSongId ||
    Date.now() < selfRetryAt
  ) {
    return;
  }
  selfLoadingSongId = key;
  const generation = ++selfLoadGeneration;

  // 只有真正拿到结果（包括接口明确返回「无歌词」）才记「取过了」；
  // 网络异常留给下一次轮询重试。
  let applied = false;

  try {
    const numericId = Number(song.id);
    let lyric: { lrcArray: ILyricText[]; lrcTimeArray: number[] };
    if (Number.isFinite(numericId)) {
      const { loadLyricText } = await import('@/services/lyricLoader');
      lyric = await loadLyricText(numericId);
    } else {
      // 本地/外挂音源的 id 不是数字，没有可取的在线歌词。
      lyric = { lrcArray: [], lrcTimeArray: [] };
    }

    // 取的过程中又切了歌、或主界面刚推了新歌词：这次结果作废。
    if (generation !== selfLoadGeneration || songKey(kernelSong) !== key || key === hostLyricSongId) {
      return;
    }

    let lrcArray = lyric.lrcArray;
    try {
      const { translateLyrics } = await import('@/services/lyricTranslation');
      lrcArray = await translateLyrics(lrcArray);
    } catch (error) {
      console.warn('翻译歌词失败，使用原始歌词：', error);
    }

    if (generation !== selfLoadGeneration || songKey(kernelSong) !== key || key === hostLyricSongId) return;
    staticData.value = {
      lrcArray,
      lrcTimeArray: lyric.lrcTimeArray,
      allTime: Number(song.dt || song.duration || 0) / 1000 || staticData.value.allTime,
      playMusic: song as SongResult
    };
    if (canPollKernel) syncIndexFromKernelTime(lastKernelTime);
    applied = true;
    console.log('[lyric] 主界面不在，已自行加载歌词:', song.name, lrcArray.length);
  } catch (error) {
    selfRetryAt = Date.now() + SELF_RETRY_DELAY;
    console.warn('[lyric] 自行加载歌词失败，稍后重试:', error);
  } finally {
    if (generation === selfLoadGeneration) selfLoadingSongId = '';
    if (applied) selfLoadedSongId = key;
  }
};

/** 问 Rust 当前在放哪首、主界面是否可用；不可用且没推送过就自己取。 */
const pollKernelSong = async () => {
  if (!canPollKernel) return;
  try {
    const state = await tauriInternals.invoke('ipc_invoke', {
      channel: 'lyric:state',
      args: []
    });
    if (!state) return;
    if (songKey(state.song) !== songKey(kernelSong)) {
      ++selfLoadGeneration;
      selfLoadingSongId = '';
      selfLoadedSongId = '';
      if (hostLyricSongId !== songKey(state.song)) hostLyricSongId = '';
      selfRetryAt = 0;
    }
    kernelSong = state.song;
    // 主界面可用：歌词由它推，别重复请求歌词接口。
    if (state.rendererAvailable !== false) return;
    if (state.song && songKey(state.song) !== hostLyricSongId) {
      void selfLoadLyric(state.song);
    }
  } catch {
    // 通道不可用（非 Tauri 环境）：保持原来的推送链路。
  }
};

/** 打开歌词窗后先等一小会儿：主界面在的话它会马上推整首歌词，别跟它抢。 */
const startupSelfLoad = async () => {
  if (staticData.value.lrcArray.length > 0) return;
  await pollKernelSong();
};

const startKernelSongWatch = () => {
  if (!canPollKernel || kernelSongTimer) return;
  kernelSongTimer = window.setInterval(pollKernelSong, SONG_POLL_INTERVAL);
};

const stopKernelSongWatch = () => {
  if (kernelSongTimer) {
    window.clearInterval(kernelSongTimer);
    kernelSongTimer = null;
  }
  if (startupSelfLoadTimer) {
    window.clearTimeout(startupSelfLoadTimer);
    startupSelfLoadTimer = null;
  }
};

// 修改数据更新处
const handleDataUpdate = (parsedData: {
  type?: string;
  nowTime: number;
  startCurrentTime: number;
  nextTime: number;
  isPlay: boolean;
  nowIndex: number;
  lrcArray?: Array<{ text: string; trText: string }>;
  lrcTimeArray?: number[];
  allTime?: number;
  playMusic?: SongResult;
}) => {
  // 确保数据存在且格式正确
  if (!parsedData) {
    console.error('Invalid update data received:', parsedData);
    return;
  }

  // 根据数据类型处理
  if (parsedData.type === 'update') {
    // AMP-PATCH: 能接收内核进度时，时间与行索引只能用内核的。
    // 否则主窗口每秒推来的旧 nowTime/nowIndex 会和内核抢时间源，当前行来回跳，
    // 表现就是「歌词一直不停滚动」。
    if (canPollKernel) return;

    // 增量更新，只更新动态数据
    dynamicData.value = {
      ...dynamicData.value,
      nowTime: parsedData.nowTime || dynamicData.value.nowTime,
      isPlay: typeof parsedData.isPlay === 'boolean' ? parsedData.isPlay : dynamicData.value.isPlay
    };

    // 更新索引（如果提供）
    if (typeof parsedData.nowIndex === 'number') {
      currentIndex.value = parsedData.nowIndex;
    }
    return;
  }

  // 完整更新或空歌词提示
  // 主界面推过这首的歌词（含「暂无歌词」）：之后不必自己再取。
  hostLyricSongId = songKey(parsedData.playMusic) || hostLyricSongId;
  ++selfLoadGeneration;
  selfLoadingSongId = '';
  // 更新静态数据
  staticData.value = {
    lrcArray: parsedData.lrcArray || [],
    lrcTimeArray: parsedData.lrcTimeArray || [],
    allTime: parsedData.allTime || 0,
    playMusic: parsedData.playMusic || ({} as SongResult)
  };

  // AMP-PATCH: 有新歌词时先按内核当前进度把行号摆正（推送里的 nowTime/nowIndex 是主窗口的，
  // 后台切歌或主窗口不在时并不可靠）。
  if (canPollKernel) {
    syncIndexFromKernelTime(lastKernelTime);
    return;
  }

  // 更新动态数据
  dynamicData.value = {
    nowTime: parsedData.nowTime || 0,
    startCurrentTime: parsedData.startCurrentTime || 0,
    nextTime: parsedData.nextTime || 0,
    isPlay: parsedData.isPlay
  };

  // 更新索引
  if (typeof parsedData.nowIndex === 'number') {
    currentIndex.value = parsedData.nowIndex;
  }
};

onMounted(() => {
  // 加载保存的字体大小
  const savedFontSize = localStorage.getItem('lyricFontSize');
  if (savedFontSize) {
    fontSize.value = Number(savedFontSize);
    lineHeight.value = fontSize.value * 2.5;
  }

  // 初始化容器高度
  updateContainerHeight();
  window.addEventListener('resize', updateContainerHeight);

  // 监听歌词数据
  windowData.electron.ipcRenderer.on('receive-lyric', (_, data) => {
    try {
      const parsedData = JSON.parse(data);
      handleDataUpdate(parsedData);
    } catch (error) {
      console.error('Error parsing lyric data:', error);
    }
  });

  // 通知主窗口歌词窗口已就绪，请求发送完整歌词数据
  windowData.electron.ipcRenderer.send('lyric-ready');

  // 主窗口可能已经不在了：自己按内核进度推进歌词。
  void startKernelSync().catch((error) => console.warn('监听内核进度失败:', error));

  // AMP-PATCH: 主界面可能已销毁或挂起，没人推歌词。等一小会儿没等到就自己取；
  // 之后每秒核对当前歌曲，后台切歌、界面被回收后都能跟上。
  startupSelfLoadTimer = window.setTimeout(() => {
    void startupSelfLoad();
  }, SELF_LOAD_DELAY);
  startKernelSongWatch();
});

onUnmounted(() => {
  window.removeEventListener('resize', updateContainerHeight);
  stopKernelSync();
  stopKernelSongWatch();
});

const checkTheme = () => {
  if (lyricSetting.value.theme === 'light') {
    lyricSetting.value.theme = 'dark';
  } else {
    lyricSetting.value.theme = 'light';
  }
};

// 主题色相关函数
const toggleThemeColorPanel = () => {
  showThemeColorPanel.value = !showThemeColorPanel.value;
};

const handleColorChange = (color: string) => {
  // 验证颜色有效性
  if (!validateColor(color)) {
    console.error('Invalid color received:', color);
    return;
  }

  try {
    currentHighlightColor.value = color;
    updateThemeColorWithTransition(color);

    // 更新 lyricSetting 中的 highlightColor
    lyricSetting.value.highlightColor = color;

    // 同时保存到专用的主题色存储
    saveLyricThemeColor(color);
  } catch (error) {
    console.error('Failed to handle color change:', error);
    // 恢复到默认颜色
    const defaultColor = getCurrentLyricThemeColor(lyricSetting.value.theme);
    currentHighlightColor.value = defaultColor;
    updateThemeColorWithTransition(defaultColor);
  }
};

const handleThemeColorPanelClose = () => {
  showThemeColorPanel.value = false;
};

// 导出重置函数以供将来使用
const resetThemeColor = () => {
  // 重置到默认颜色
  const defaultColor = getCurrentLyricThemeColor(lyricSetting.value.theme);

  // 更新所有相关状态
  currentHighlightColor.value = defaultColor;
  lyricSetting.value.highlightColor = undefined;
  updateThemeColorWithTransition(defaultColor);

  // 清除专用存储
  try {
    const settings = loadLyricSettings();
    delete settings.highlightColor;
    saveLyricSettings(settings);
  } catch (error) {
    console.error('Failed to reset theme color:', error);
  }
};

// 验证和修复颜色设置
const validateAndFixColorSettings = () => {
  try {
    // 检查当前高亮颜色是否有效
    if (currentHighlightColor.value && !validateColor(currentHighlightColor.value)) {
      console.warn('Current highlight color is invalid, resetting to default');
      const defaultColor = getCurrentLyricThemeColor(lyricSetting.value.theme);
      currentHighlightColor.value = defaultColor;
      lyricSetting.value.highlightColor = undefined;
      updateCSSVariable('--lyric-highlight-color', defaultColor);
    }

    // 检查 lyricSetting 中的颜色是否有效
    if (lyricSetting.value.highlightColor && !validateColor(lyricSetting.value.highlightColor)) {
      console.warn('Stored highlight color is invalid, removing it');
      lyricSetting.value.highlightColor = undefined;
    }
  } catch (error) {
    console.error('Failed to validate color settings:', error);
    // 完全重置到默认状态
    const defaultColor = getCurrentLyricThemeColor(lyricSetting.value.theme);
    currentHighlightColor.value = defaultColor;
    lyricSetting.value.highlightColor = undefined;
    updateCSSVariable('--lyric-highlight-color', defaultColor);
  }
};

// 暴露函数
defineExpose({
  resetThemeColor,
  validateAndFixColorSettings
});

const updateCSSVariable = (name: string, value: string) => {
  document.documentElement.style.setProperty(name, value);
};

const updateThemeColorWithTransition = (newColor: string) => {
  // 添加过渡类
  const lyricWindow = document.querySelector('.lyric-window');
  if (lyricWindow) {
    lyricWindow.classList.add('color-transitioning');
  }

  // 更新CSS变量
  updateCSSVariable('--lyric-highlight-color', newColor);

  // 移除过渡类
  setTimeout(() => {
    if (lyricWindow) {
      lyricWindow.classList.remove('color-transitioning');
    }
  }, 300);
};

const initializeThemeColor = () => {
  // 优先从 lyricSetting 中读取颜色
  let savedColor = lyricSetting.value.highlightColor;

  // 如果 lyricSetting 中没有，则从专用存储中读取
  if (!savedColor) {
    savedColor = loadLyricThemeColor();
    // 如果从专用存储中读取到了颜色，同步到 lyricSetting
    if (savedColor) {
      lyricSetting.value.highlightColor = savedColor;
    }
  }

  if (savedColor) {
    const optimizedColor = getCurrentLyricThemeColor(lyricSetting.value.theme);
    currentHighlightColor.value = optimizedColor;
    updateCSSVariable('--lyric-highlight-color', optimizedColor);
  } else {
    // 如果没有保存的颜色，使用默认颜色
    const defaultColor = getCurrentLyricThemeColor(lyricSetting.value.theme);
    currentHighlightColor.value = defaultColor;
    updateCSSVariable('--lyric-highlight-color', defaultColor);
  }
};

// const handleTop = () => {
//   lyricSetting.value.isTop = !lyricSetting.value.isTop;
//   windowData.electron.ipcRenderer.send('top-lyric', lyricSetting.value.isTop);
// };

const handleLock = () => {
  // 只切换状态：穿透由 watch 通知 Rust（锁定后页面收不到鼠标事件，必须由 Rust 轮询接管）
  lyricSetting.value.isLock = !lyricSetting.value.isLock;
};

const handleClose = () => {
  windowData.electron.ipcRenderer.send('close-lyric');
};

const cycleDisplayMode = () => {
  const modes: Array<'scroll' | 'single' | 'double'> = ['scroll', 'single', 'double'];
  const current = modes.indexOf(lyricSetting.value.displayMode);
  lyricSetting.value.displayMode = modes[(current + 1) % modes.length];
};

// 安全保存歌词设置
const saveLyricSettings = (settings: typeof lyricSetting.value) => {
  try {
    localStorage.setItem('lyricData', JSON.stringify(settings));
  } catch (error) {
    console.error('Failed to save lyric settings:', error);
  }
};

watch(
  () => lyricSetting.value,
  (newValue) => {
    saveLyricSettings(newValue);
  },
  { deep: true }
);

// 监听主题切换，自动调整颜色
watch(
  () => lyricSetting.value.theme,
  (newTheme) => {
    if (currentHighlightColor.value) {
      const optimizedColor = getCurrentLyricThemeColor(newTheme);
      currentHighlightColor.value = optimizedColor;
      updateThemeColorWithTransition(optimizedColor);
    }
  }
);

// 双行模式：分组切换时触发淡出淡入过渡
// timer 类型必须为 ReturnType<typeof setTimeout> | null，不能用 number
let groupFadeTimer: ReturnType<typeof setTimeout> | null = null;

watch(currentGroupIndex, () => {
  if (displayMode.value !== 'double') return;
  if (groupFadeTimer !== null) clearTimeout(groupFadeTimer);
  isGroupTransitioning.value = true;
  groupFadeTimer = setTimeout(() => {
    isGroupTransitioning.value = false;
    groupFadeTimer = null;
  }, 300);
});

let dragPosition: { x: number; y: number } | null = null;
let lastMoveTime = 0;
const moveThrottleMs = 10;

const finishDrag = () => {
  if (!dragPosition) return;
  dragPosition = null;
  document.removeEventListener('mousemove', handleDragMove);
  window.removeEventListener('mouseup', handleDragMouseUp, true);
  window.removeEventListener('blur', finishDrag);
  windowData.electron.ipcRenderer.send('lyric-drag-end');
};

const handleDragMouseUp = (e: MouseEvent) => {
  if (e.button === 0) {
    finishDrag();
  }
};

const handleDragMove = (e: MouseEvent) => {
  if (!dragPosition) return;
  // 原生拖动可能接管 mouseup；先检查按键，再做节流，避免松开后仍发送位移。
  if ((e.buttons & 1) === 0 || lyricSetting.value.isLock) {
    finishDrag();
    return;
  }

  const now = performance.now();
  if (now - lastMoveTime < moveThrottleMs) return;
  lastMoveTime = now;

  const deltaX = e.screenX - dragPosition.x;
  const deltaY = e.screenY - dragPosition.y;
  if (deltaX !== 0 || deltaY !== 0) {
    windowData.electron.ipcRenderer.send('lyric-drag-move', { deltaX, deltaY });
    dragPosition = { x: e.screenX, y: e.screenY };
  }
};

const handleMouseDown = (e: MouseEvent) => {
  if (
    e.button !== 0 ||
    lyricSetting.value.isLock ||
    (e.target as HTMLElement).closest('.control-buttons, .font-size-controls, .play-controls')
  ) {
    return;
  }

  finishDrag();
  dragPosition = { x: e.screenX, y: e.screenY };
  lastMoveTime = performance.now();

  windowData.electron.ipcRenderer.send('lyric-drag-start');

  document.addEventListener('mousemove', handleDragMove);
  window.addEventListener('mouseup', handleDragMouseUp, true);
  window.addEventListener('blur', finishDrag);
};

onUnmounted(() => {
  finishDrag();
  if (groupFadeTimer !== null) {
    clearTimeout(groupFadeTimer);
    groupFadeTimer = null;
  }
});

onMounted(() => {
  window.addEventListener('resize', handleWindowResize);
  windowData.electron.ipcRenderer.on('lyric-lock-changed', handleLockChanged);

  // 初始化主题色
  initializeThemeColor();

  // 验证和修复颜色设置
  validateAndFixColorSettings();
});

onUnmounted(() => {
  window.removeEventListener('resize', handleWindowResize);
  windowData.electron.ipcRenderer.removeListener('lyric-lock-changed', handleLockChanged);
});

// 添加播放控制相关的函数
const handlePlayPause = () => {
  windowData.electron.ipcRenderer.send('control-back', 'playpause');
};

const handlePrev = () => {
  windowData.electron.ipcRenderer.send('control-back', 'prev');
};

const handleNext = () => {
  windowData.electron.ipcRenderer.send('control-back', 'next');
};
</script>

<style scoped>
html,
body,
#app {
  background-color: transparent !important;
  box-shadow: none !important;
  border: none !important;
}
</style>

<style lang="scss" scoped>
.lyric-window {
  width: 100vw;
  height: 100vh;
  position: relative;
  overflow: hidden;
  background: transparent !important;
  user-select: none;
  transition: background-color 0.3s ease;
  cursor: default;
  border-radius: 14px;

  &.color-transitioning {
    .lyric-text-inner {
      transition: background 0.3s cubic-bezier(0.4, 0, 0.2, 1) !important;
    }

    .control-button {
      i {
        transition: color 0.3s cubic-bezier(0.4, 0, 0.2, 1) !important;
      }
    }
  }

  &:hover,
  &:focus-within {
    .control-bar {
      opacity: 1;
      visibility: visible;
    }
  }

  &:active {
    cursor: grabbing;
  }

  &.dark {
    --text-color: #e6e6e6;
    --text-secondary: #ffffffea;
    --highlight-color: var(--lyric-highlight-color, #1ed760);
    --control-bg: rgba(124, 124, 124, 0.3);
    &:hover:not(.lyric_lock) {
      background: rgba(44, 44, 44, 0.466) !important;
    }
  }

  &.light {
    --text-color: #383838;
    --text-secondary: #282828ae;
    --highlight-color: var(--lyric-highlight-color, #1db954);
    --control-bg: rgba(38, 38, 38, 0.532);
    &:hover:not(.lyric_lock) {
      background: rgba(0, 0, 0, 0.434) !important;
    }
  }
}

.control-bar {
  position: absolute;
  top: 10px;
  left: 0;
  right: 0;
  height: 80px;
  display: flex;
  justify-content: space-between;
  align-items: start;
  padding: 0 20px;
  opacity: 0;
  visibility: hidden;
  transition:
    opacity 0.2s ease,
    visibility 0.2s ease;
  z-index: 100;

  .lyric_lock & {
    opacity: 1;
    visibility: visible;
  }

  .font-size-controls {
    -webkit-app-region: no-drag;
    color: var(--text-color);
    display: flex;
    align-items: center;
    gap: 16px;
  }

  .play-controls {
    position: absolute;
    top: 0px;
    left: 50%;
    transform: translateX(-50%);
    display: flex;
    align-items: center;
    gap: 16px;
    -webkit-app-region: no-drag;

    .play-button {
      width: 36px;
      height: 36px;
      i {
        font-size: 24px;
      }
    }
  }

  .control-buttons {
    -webkit-app-region: no-drag;
  }
}

.control-buttons {
  display: flex;
  gap: 16px;
  -webkit-app-region: no-drag;
}

.control-button {
  width: 36px;
  height: 36px;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  border-radius: 8px;
  color: var(--text-color);
  transition: all 0.2s ease;
  &:hover {
    background: var(--control-bg);
  }

  i {
    font-size: 20px;
    text-shadow: 0 0 10px rgba(0, 0, 0, 0.3);

    &.active {
      color: var(--highlight-color);
    }
  }

  &.theme-color-button {
    &.active {
      background: var(--control-bg);

      i {
        color: var(--highlight-color);
      }
    }
  }
}

.lyric-container {
  position: absolute;
  top: 80px;
  left: 0;
  right: 0;
  bottom: 0;
  overflow: hidden;
  z-index: 100;
}

// 单行模式容器：垂直居中，单行展示
.lyric-single-mode {
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 0 20px;

  .lyric-line {
    width: 100%;
    text-align: center;
  }
}

// 双行模式容器
.lyric-double-mode {
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 0 20px;
  // 分组切换淡出淡入
  transition: opacity 0.15s ease;

  &.group-fade {
    opacity: 0;
  }

  .lyric-line {
    width: 100%;
    text-align: center;
    // 同组非当前行：稍微暗化
    opacity: 0.55;
    transition: opacity 0.25s ease;

    &.lyric-line-current {
      opacity: 1;
      transform: scale(1.03);
    }
  }
}

.lyric-scroll {
  height: 100%;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  justify-content: flex-start;
  align-items: center;
  mask-image: linear-gradient(to bottom, transparent 0%, black 20%, black 80%, transparent 100%);
}

.lyric-wrapper {
  will-change: transform;
  padding: 20vh 0;
  transform-origin: center center;
  transition: transform 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}

.lyric-line {
  padding: 4px 20px;
  text-align: center;
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
  display: flex;
  flex-direction: column;
  justify-content: center;
  align-items: center;

  &.lyric-line-current {
    transform: scale(1.05);
    opacity: 1;

    // 当前播放歌词的特殊样式
    .lyric-text {
      // 移除阴影，避免干扰渐变效果
      text-shadow: none;

      .lyric-text-inner {
        // 为渐变文字添加轻微的外发光
        filter: drop-shadow(0 0 2px rgba(0, 0, 0, 0.5));
        // 确保渐变效果清晰
        -webkit-font-smoothing: antialiased;
      }
    }
  }

  &.lyric-line-passed {
    opacity: 0.6;
  }
}

.lyric-text {
  font-weight: 600;
  margin-bottom: 2px;
  color: var(--text-color);
  white-space: pre-wrap;
  word-break: break-all;
  transition: transform 0.2s ease;
  line-height: 1.4;
  // 优化字体渲染
  text-rendering: optimizeLegibility;
  -webkit-font-smoothing: antialiased;
  -moz-osx-font-smoothing: grayscale;

  // 为非当前播放的歌词添加阴影效果
  text-shadow:
    0 0 2px rgba(0, 0, 0, 0.8),
    0 1px 1px rgba(0, 0, 0, 0.6),
    0 0 4px rgba(255, 255, 255, 0.2);

  .lyric-text-inner {
    transition: background 0.3s ease;
  }

  // 逐字歌词样式
  .word-by-word-lyric {
    display: inline-block;
    text-align: center;

    .lyric-word {
      display: inline-block;
      font-weight: inherit;
      font-size: inherit;
      letter-spacing: inherit;
      line-height: inherit;
      position: relative;
      text-rendering: optimizeLegibility;
      -webkit-font-smoothing: antialiased;
      -moz-osx-font-smoothing: grayscale;
    }
  }
}

.lyric-translation {
  color: var(--text-secondary);
  white-space: pre-wrap;
  word-break: break-all;
  transition: font-size 0.2s ease;
  line-height: 1.4;

  // 为翻译文本也添加阴影效果，但稍微轻一些
  text-shadow:
    0 0 2px rgba(0, 0, 0, 0.7),
    0 1px 1px rgba(0, 0, 0, 0.5),
    0 0 4px rgba(255, 255, 255, 0.2),
    1px 1px 1px rgba(0, 0, 0, 0.4),
    -1px -1px 1px rgba(0, 0, 0, 0.4);
}

.lyric-empty {
  text-align: center;
  color: var(--text-secondary);
  font-size: 16px;
  padding: 20px;

  // 为空歌词提示也添加阴影效果
  text-shadow:
    0 0 2px rgba(0, 0, 0, 0.7),
    0 1px 1px rgba(0, 0, 0, 0.5),
    0 0 4px rgba(255, 255, 255, 0.2);
}

body {
  background-color: transparent !important;
  margin: 0;
}

.lyric-content {
  transition: font-size 0.2s ease;
}

.lyric-line-current {
  opacity: 1;
}

.control-bar {
  .control-buttons {
    .control-button {
      &:not(:has(.ri-lock-line)):not(:has(.ri-lock-unlock-line)) {
        .lyric_lock & {
          display: none;
        }
      }
    }
  }

  .lyric_lock & .font-size-controls {
    display: none;
  }

  .lyric_lock & .play-controls {
    display: none;
  }
}

.lyric_lock {
  background: transparent;
  &:hover {
    background: transparent;
  }

  #lyric-lock {
    position: absolute;
    top: 0;
    right: 72px;
    background: var(--control-bg);
  }
}

#lyric-lock {
  padding: 0;
  border: 0;
  background: transparent;

  &:hover,
  &:focus-visible {
    background: var(--control-bg);
  }

  &:focus-visible {
    outline: 2px solid var(--highlight-color);
    outline-offset: 2px;
  }
}
</style>
