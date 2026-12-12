// Strings the page writes after load, in every language the site ships. The
// prose lives in the HTML, one directory per language; this file covers only
// the graph controls and installation copy feedback.
//
// Keys are the page's <html lang>: "en", "ko", "zh-Hans", "ja". Placeholders
// are digits the page formatted itself, never anything a reader supplied, which
// is why the templates may carry markup through innerHTML.

export const STRINGS = {
  en: {
    copied: "Copied",
    copySuccess: "Installation command copied.",
    copyError: "Could not copy. The command is selected for manual copying.",
    replay: "Replay",
    stop: "Stop",
    seed: 'The first request seeds the dictionary. Portway sends <b class="w">{wire} B</b> of compressed data.',
    turn: 'Turn {turn} took <b class="w">{wire} B</b> to send a <b>{body} B</b> request.',
  },
  ko: {
    copied: "복사 완료",
    copySuccess: "설치 명령을 복사했습니다.",
    copyError: "복사하지 못했습니다. 선택된 명령을 직접 복사해 주세요.",
    replay: "재생",
    stop: "정지",
    seed: '첫 요청은 사전을 만들기 위해 전체를 <b class="w">{wire} B</b>로 압축해 보냅니다.',
    turn: '{turn}턴의 요청 원본은 <b>{body} B</b>, 전송량은 <b class="w">{wire} B</b>입니다.',
  },
  "zh-Hans": {
    copied: "已复制",
    copySuccess: "已复制安装命令。",
    copyError: "无法复制。命令已选中，请手动复制。",
    replay: "重播",
    stop: "停止",
    seed: '第一轮将完整请求压缩至 <b class="w">{wire} B</b> 发送，用于建立词典。',
    turn: '第 {turn} 轮的请求为 <b>{body} B</b>，实际传输了 <b class="w">{wire} B</b>。',
  },
  ja: {
    copied: "コピー済み",
    copySuccess: "インストールコマンドをコピーしました。",
    copyError: "コピーできませんでした。選択されたコマンドを手動でコピーしてください。",
    replay: "再生",
    stop: "停止",
    seed: '最初は全体を <b class="w">{wire} B</b> に圧縮して送り、辞書を作ります。',
    turn: '{turn} ターン目は <b>{body} B</b> のリクエストを <b class="w">{wire} B</b> で送りました。',
  },
};

// The page declares its own language, and English is what a page without one
// gets. A tag the table does not carry falls back to its language subtag, so a
// browser reporting "ko-KR" for a Korean page still lands on Korean.
export function strings(lang) {
  const tag = String(lang || "");
  if (tag.toLowerCase().startsWith("zh")) return STRINGS["zh-Hans"];
  return STRINGS[tag] ?? STRINGS[tag.split("-")[0]] ?? STRINGS.en;
}
