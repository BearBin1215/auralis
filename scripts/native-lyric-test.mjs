// 隔离 debug 实例回归：设置 AURALIS_DEBUG_IPC=1、AURALIS_TEST_ROOT、AURALIS_LYRIC_STATUS_FILE、AURALIS_AUDIO_STATUS_FILE。
// 应用标识必须为 com.auralis.app.regression；后台阶段通过再次启动同一程序恢复主窗口。
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { spawn } from 'node:child_process';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';

const root = process.env.AURALIS_TEST_ROOT || join(tmpdir(), 'auralis-native-lyric-regression');
const port = process.env.CDP_PORT || 9333;
const mode = process.env.AURALIS_BACKGROUND_MODE || 'destroy';
const exe = resolve(process.env.AURALIS_TEST_EXE || 'src-tauri/target/debug/auralis.exe');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const read = name => JSON.parse(readFileSync(join(root, name), 'utf8'));
const targets = () => fetch(`http://127.0.0.1:${port}/json`).then(r => r.json()).catch(() => []);
async function until(fn, name, timeout = 15000) {
  const end = Date.now() + timeout;
  do { try { const result = await fn(); if (result) return result; } catch {} await delay(100); } while (Date.now() < end);
  throw new Error('等待超时：' + name);
}
async function attach() {
  await delay(800);
  const target = await until(async () => (await targets()).find(t => t.type === 'page'), '主窗口');
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let id = 0; const pending = new Map();
  ws.onmessage = event => {
    const message = JSON.parse(event.data); const slot = pending.get(message.id);
    if (slot) { clearTimeout(slot.timer); pending.delete(message.id); message.error ? slot.reject(Error(JSON.stringify(message.error))) : slot.resolve(message.result); }
  };
  const ev = expression => new Promise((resolve, reject) => {
    const requestId = ++id; const timer = setTimeout(() => { pending.delete(requestId); reject(Error('CDP 超时')); }, 15000);
    pending.set(requestId, {timer, reject, resolve: result => result.exceptionDetails ? reject(Error(result.exceptionDetails.exception?.description || result.exceptionDetails.text)) : resolve(result.result.value)});
    ws.send(JSON.stringify({id:requestId,method:'Runtime.evaluate',params:{expression,awaitPromise:true,returnByValue:true}}));
  });
  const invoke = (command, args = {}) => ev(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)},${JSON.stringify(args)})`);
  await until(() => ev(`!!document.querySelector('.app-container:not([inert])') && !!window.electron`), '主窗口接管');
  return {ev, invoke, send:(channel,...args)=>invoke('ipc_send',{channel,args}), channel:(channel,...args)=>invoke('ipc_invoke',{channel,args}), close:()=>ws.close()};
}

mkdirSync(join(root,'music'), {recursive:true});
const wave = Buffer.alloc(44 + 22050 * 2 * 12);
wave.write('RIFF'); wave.writeUInt32LE(wave.length-8,4); wave.write('WAVEfmt ',8); wave.writeUInt32LE(16,16);
wave.writeUInt16LE(1,20); wave.writeUInt16LE(1,22); wave.writeUInt32LE(22050,24); wave.writeUInt32LE(44100,28);
wave.writeUInt16LE(2,32); wave.writeUInt16LE(16,34); wave.write('data',36); wave.writeUInt32LE(wave.length-44,40);
const lines = [0,3000,6000,9000].map((startTime,index)=>({text:`原生歌词 ${index+1}`,trText:`Translation ${index+1}`,startTime,duration:3000,
  words:[{text:'原生歌词',startTime,duration:1500,space:true},{text:String(index+1),startTime:startTime+1500,duration:1500}]}));
const songs = [0,1].map(index=>{
  const path=join(root,'music',`native-${index}.wav`); writeFileSync(path,wave);
  return {id:index ? 999999998 : 'native-0',name:`原生歌词验收 ${index}`,source:'local',ar:[{name:'Test'}],al:{name:'Test'},dt:12000,
    playMusicUrl:`local:///${path}`,...(index ? {} : {lyric:{lrcArray:lines.map(line=>({...line,text:`歌曲 ${index} ${line.text}`})),lrcTimeArray:[0,3,6,9]}})};
});
let app = await attach();
try {
  assert.ok((await app.ev('window.__AURALIS_BOOTSTRAP__.appDataDir')).endsWith('com.auralis.app.regression'));
  await app.invoke('settings_update',{patch:{backgroundMode:mode,autoPlay:false,enableDiskCache:true}});
  const cached = {yrc:{lyric:lines.map((line,index)=>`[${line.startTime},3000](${line.startTime},1500,0)缓存歌词（现场）(live) (${line.startTime+1500},1500,0)${index+1}`).join('\n')},
    tlyric:{lyric:lines.map((_,index)=>`[00:0${index*3}.00]Cached translation ${index+1}`).join('\n')}};
  assert.equal(await app.channel('cache-lyric',songs[1].id,cached),true);
  await app.channel('sleep-timer:sync',{type:'none',value:0});
  await app.invoke('audio_stop');
  await app.send('close-lyric');
  await until(async()=>!(await app.channel('lyric:is-open')),'关闭旧歌词窗');
  await app.ev(`(async()=>{const pinia=document.querySelector('#app').__vue_app__.config.globalProperties.$pinia;
    const playlist=pinia._s.get('playlist');playlist.setPlayList(${JSON.stringify(songs)},true);playlist.playMode=0;
    pinia._s.get('playerCore').playMusic=${JSON.stringify(songs[0])};
    return true;})()`);
  await delay(500);
  await app.channel('queue:sync',{songs,mode:0,index:0,currentSongId:songs[0].id,isFm:false});
  await app.invoke('audio_play',{url:songs[0].playMusicUrl,track:songs[0],options:{volume:0,paused:true,rate:1,eqEnabled:false,eqGains:[]}});
  await app.invoke('audio_seek',{secs:0});
  const lyricButton = "document.querySelector('.music-play-bar .ri-netease-cloud-music-line')";
  await app.ev(`${lyricButton}.click()`);
  await until(()=>app.ev(`${lyricButton}.classList.contains('text-green-500')`),'播放栏同步开窗');
  await until(()=>read('lyric-status.json').song?.id===songs[0].id && read('lyric-status.json').lineCount===4 && read('lyric-status.json').index===0,'原生歌词加载');
  assert.equal((await targets()).filter(t=>t.type==='page').length,1);
  assert.equal(read('lyric-status.json').translation,'Translation 1');
  assert.equal(read('lyric-status.json').wordCount,2);
  const hostLines = songs[0].lyric.lrcArray.map(line => ({ ...line, trText: '来自主窗口的译文' }));
  await app.ev(`window.api.sendLyric(${JSON.stringify({playMusic:{id:songs[0].id},lrcArray:hostLines})})`);
  await until(()=>read('lyric-status.json').translation==='来自主窗口的译文','主窗口补充译文');
  await app.send('send-lyric',{playMusic:{id:'stale-track'},lrcArray:[{text:'旧曲歌词'}]});
  await delay(200);
  assert.equal(read('lyric-status.json').translation,'来自主窗口的译文');
  console.log('PASS 原生窗口加载歌词、逐字数据和译文，不新增 WebView');
  await app.invoke('audio_seek',{secs:7});
  await until(()=>read('lyric-status.json').index===2,'暂停定位');
  await app.channel('lyric:correction',songs[0].id,3);
  await until(()=>read('lyric-status.json').index===3 && read('lyric-status.json').correction===3,'歌词校正');
  await app.channel('lyric:correction',songs[0].id,0);
  await app.invoke('audio_stop');
  await delay(300);
  assert.equal(read('lyric-status.json').index,2);
  await app.invoke('audio_set_volume',{volume:0});
  await delay(200);
  assert.equal(read('lyric-status.json').index,2);
  console.log('PASS 暂停定位、校正和停止后保留歌词位置');
  await app.send('debug-lyric-lock',true);
  await until(()=>read('lyric-status.json').settings.isLock,'锁定');
  await app.send('close-lyric');
  await until(async()=>!(await app.channel('lyric:is-open')),'关闭');
  await until(()=>app.ev(`!${lyricButton}.classList.contains('text-green-500')`),'播放栏同步关窗');
  await app.send('open-lyric');
  await until(async()=>await app.channel('lyric:is-open')
    && read('lyric-status.json').settings.isLock && read('lyric-status.json').index===2,'重开保留设置及进度');
  await app.send('debug-lyric-lock',false);
  await until(()=>!read('lyric-status.json').settings.isLock,'解锁');
  console.log('PASS 歌词窗口关闭重开和锁定设置持久化');
  await app.invoke('audio_play',{url:songs[0].playMusicUrl,track:songs[0],options:{volume:0,paused:false,rate:1,eqEnabled:false,eqGains:[]}});
  await app.invoke('audio_seek',{secs:10.8});
  await app.send('mini-tray'); app.close(); app=null;
  if(mode==='destroy') await until(async()=>!(await targets()).some(t=>t.type==='page'),'主 WebView 销毁');
  else assert.ok((await targets()).some(t=>t.type==='page'),'挂起模式保留主 WebView');
  await until(()=>read('lyric-status.json').song?.id===songs[1].id && read('lyric-status.json').lineCount===4 && read('lyric-status.json').playing,'后台自然切歌');
  assert.match(read('lyric-status.json').text,/缓存歌词（现场）\(live\)/);
  assert.equal(read('lyric-status.json').wordCount,2);
  assert.match(read('lyric-status.json').translation,/Cached translation/);
  const before=read('lyric-status.json').positionSecs;
  await delay(1200);
  assert.ok(read('lyric-status.json').positionSecs>before+0.5);
  console.log(`PASS ${mode} 后台模式下原生歌词继续播放，并从磁盘缓存加载下一首逐字歌词与译文`);
  const restore=spawn(exe,[],{detached:true,stdio:'ignore',windowsHide:true});restore.unref();
  app=await attach();
  assert.equal((await app.channel('queue:state')).nowPlaying.id,songs[1].id);
  await app.channel('sleep-timer:sync',{type:'time',value:1,endTime:Date.now()+1000});
  await app.send('mini-tray');app.close();app=null;
  await until(()=>read('audio-status.json').paused && !read('lyric-status.json').playing,'后台定时暂停');
  console.log('PASS 后台定时暂停同步到原生歌词');
  const reopen=spawn(exe,[],{detached:true,stdio:'ignore',windowsHide:true});reopen.unref();
  app=await attach();
  await app.send('close-lyric');await app.invoke('audio_stop');
  console.log('PASS 原生歌词回归完成');
} finally { app?.close(); }
