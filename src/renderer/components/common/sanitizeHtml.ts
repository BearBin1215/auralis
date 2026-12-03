/**
 * 更新日志（release notes）HTML 白名单净化器。
 *
 * 背景：UpdateModal 把远端更新接口返回的 release notes 交给 marked 解析成 HTML，
 * 再通过 v-html 渲染。marked 默认不过滤 HTML，release notes 里一旦出现
 * `<img src=x onerror=...>`、`<script>` 或 `javascript:` 链接，就会在 Tauri webview
 * 里执行；因此渲染前必须先净化。
 *
 * 取舍：这里选择「白名单标签 + 保留排版」而不是「按纯文本渲染」或引入 DOMPurify：
 * 1. 按纯文本渲染会丢掉标题、列表、代码块等结构，UpdateModal 里那套针对
 *    h1/h2/h3/ul/ol/pre/table 的样式全部失效，更新说明会变成一大段文字；
 * 2. 上游没有 DOMPurify，为这一处新增依赖不值得（Tauri 还要多打一份包）。
 * 所以自己写一个极小的净化器：只输出白名单标签，元素一律新建、只保留 a 的
 * http(s) 链接，其余属性全部丢弃，未知标签拆掉标签保留文本。
 */

/** 允许保留的标签（marked 的常规输出范围）。 */
const ALLOWED_TAGS = new Set([
  'P',
  'BR',
  'STRONG',
  'B',
  'EM',
  'I',
  'DEL',
  'S',
  'A',
  'CODE',
  'PRE',
  'BLOCKQUOTE',
  'H1',
  'H2',
  'H3',
  'H4',
  'H5',
  'H6',
  'UL',
  'OL',
  'LI',
  'HR',
  'TABLE',
  'THEAD',
  'TBODY',
  'TR',
  'TH',
  'TD'
]);

/** 连同内容一起丢弃的标签（脚本、样式、内嵌页面、表单控件等）。 */
const DROP_WITH_CONTENT = new Set([
  'SCRIPT',
  'STYLE',
  'IFRAME',
  'FRAME',
  'FRAMESET',
  'OBJECT',
  'EMBED',
  'APPLET',
  'LINK',
  'META',
  'BASE',
  'FORM',
  'INPUT',
  'BUTTON',
  'TEXTAREA',
  'SELECT',
  'OPTION',
  'SVG',
  'MATH',
  'TEMPLATE',
  'NOSCRIPT',
  'AUDIO',
  'VIDEO',
  'SOURCE',
  'TRACK',
  'CANVAS',
  'PORTAL'
]);

/** 只允许 http(s) 链接；javascript:/data: 等一律降级为纯文本。 */
const SAFE_HREF_PATTERN = /^https?:\/\/[^\s]+$/i;

/** 递归净化单个节点，返回可安全插入文档的节点数组。 */
const sanitizeNode = (node: Node): Node[] => {
  // 文本节点是安全的，重新创建一份副本即可。
  if (node.nodeType === Node.TEXT_NODE) {
    return [document.createTextNode(node.textContent ?? '')];
  }

  // 注释、CDATA 等非元素节点直接丢弃。
  if (node.nodeType !== Node.ELEMENT_NODE) {
    return [];
  }

  const element = node as Element;
  const tag = element.tagName.toUpperCase();

  if (DROP_WITH_CONTENT.has(tag)) {
    return [];
  }

  // 先递归处理子节点，子节点已是安全集合。
  const safeChildren: Node[] = [];
  for (const child of Array.from(element.childNodes)) {
    safeChildren.push(...sanitizeNode(child));
  }

  // 不在白名单里的标签（div/span/img 等）拆掉标签，只保留内部文本。
  if (!ALLOWED_TAGS.has(tag)) {
    return safeChildren;
  }

  // 元素全部新建，天然不会带上 onerror/style/class 等任何原属性。
  const safeElement = document.createElement(tag.toLowerCase());

  if (tag === 'A') {
    const href = (element.getAttribute('href') ?? '').trim();
    if (!SAFE_HREF_PATTERN.test(href)) {
      // 不安全的链接只保留文字，不保留可点击能力。
      return safeChildren;
    }
    safeElement.setAttribute('href', href);
    safeElement.setAttribute('target', '_blank');
    safeElement.setAttribute('rel', 'noopener noreferrer');
  }

  for (const child of safeChildren) {
    safeElement.appendChild(child);
  }

  return [safeElement];
};

/**
 * 净化 release notes 的 HTML 片段，返回可交给 v-html 的安全 HTML。
 *
 * 解析用 DOMParser：它生成的文档是惰性的，脚本不会执行、图片不会加载，
 * 随后逐个节点重建，输出里只剩下白名单标签。
 */
export const sanitizeReleaseNotesHtml = (html: string): string => {
  const parsed = new DOMParser().parseFromString(html, 'text/html');
  const container = document.createElement('div');

  for (const child of Array.from(parsed.body.childNodes)) {
    for (const safeNode of sanitizeNode(child)) {
      container.appendChild(safeNode);
    }
  }

  return container.innerHTML;
};