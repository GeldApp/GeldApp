import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode, type SetStateAction } from 'react';
import { ArrowDownLeft, ArrowUpRight, ArrowRight, ArrowLeftRight, Plus, LayoutDashboard, Wallet, ChartNoAxesCombined, Settings, Search, ChevronDown, ChevronRight, Check, X, Download, Upload, ShieldCheck, SlidersHorizontal, Ellipsis, Coffee, ShoppingBag, ShoppingBasket, TrainFront, House, Heart, Music2, CircleHelp, Landmark, Sparkles, Eye, EyeOff, LockKeyhole, FileText, CheckCheck } from 'lucide-react';
import { categories, MAX_BACKUP_BYTES, MAX_CSV_BYTES, MAX_LEDGER_BYTES, money, parseMoney, parseCsv, importTransactions, exportCsv, validIban, today, validateLedger, type Ledger, type Transaction, type Category, type Account } from './domain';
import { demoLedger } from './demo';
import { getVaultStatus, getVaultSessionSnapshot, loadLedger, saveLedger, serializeLedger, restoreBrowserLedger, LedgerRecoveryRequired, readUtf8File, download, encryptBackup, decryptBackup, lockVault, setVaultBiometric, vaultActivity, type VaultStatus } from './storage';
import { VaultGate } from './Vault';
import { BrowserRecovery, Recovery, RecoveryExtractor } from './Recovery';
import { defaultDataProtectionGroupDeclared } from './biometric-status';
import { applyIfCurrent, LatestRequest, lockAfterSaves, SessionEpoch, shouldSendActivityPing, type VaultLockedEvent, type VaultSessionActiveEvent } from './session';
import { getVersion } from '@tauri-apps/api/app';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import packageMetadata from '../package.json';
import { parseStrictJson } from './strict-json';
type Page = 'Overview' | 'Transactions' | 'Accounts' | 'Budgets' | 'Payments' | 'Settings';
type Modal = 'account' | 'transaction' | 'payment' | 'budget' | 'import' | 'backup' | 'restore' | 'restore-json' | null;
const categoryIcons:Record<string,typeof Coffee>={'Groceries':ShoppingBasket,'Food & drink':Coffee,'Shopping':ShoppingBag,'Transport':TrainFront,'Home':House,'Health':Heart,'Subscriptions':Music2,'Income':ArrowDownLeft,'Transfers':ArrowLeftRight,'Other':Ellipsis};
const categoryColors:Record<string,string>={'Groceries':'mint','Food & drink':'peach','Shopping':'lilac','Transport':'blue','Home':'sand','Subscriptions':'pink','Health':'mint','Income':'mint','Transfers':'blue','Other':'sand'};
function CategoryIcon({category}:{category:string}) { const Icon=categoryIcons[category] || Ellipsis; return <span className={`merchant-icon ${categoryColors[category] || 'sand'}`}><Icon size={19}/></span>; }
function Field({label,children}:{label:string;children:ReactNode}) { return <label className="field"><span>{label}</span>{children}</label>; }
export default function App() {
 const [appVersion,setAppVersion]=useState(packageMetadata.version);
 const [ledger,setLedgerState]=useState<Ledger|null>(null); const [loadError,setLoadError]=useState(''); const [vaultStatus,setVaultStatusState]=useState<VaultStatus|null>(null); const [page,setPage]=useState<Page>('Overview');
 const [modal,setModal]=useState<Modal>(null); const [error,setError]=useState(''); const [busy,setBusy]=useState(false); const [locking,setLocking]=useState(false); const [toast,setToast]=useState('');
 const [query,setQuery]=useState(''); const [accountFilter,setAccountFilter]=useState('all'); const [categoryFilter,setCategoryFilter]=useState('all');
 const [month,setMonth]=useState(today().slice(0,7)); const [chartRange,setChartRange]=useState('6 months'); const [hidden,setHidden]=useState(false); const [selected,setSelected]=useState<Transaction|null>(null); const [suspendedUi,setSuspendedUi]=useState(false);
 const [saveError,setSaveError]=useState(''); const [saved,setSaved]=useState(false); const fileRef=useRef<HTMLInputElement>(null);
 const saveQueue=useRef(Promise.resolve());
 const skipNextSave=useRef(false);
 const [recoveryRaw,setRecoveryRaw]=useState<string|null>(null);
 const ledgerRef=useRef<Ledger|null>(null);
 const vaultStatusRef=useRef<VaultStatus|null>(null);
 const sessionRef=useRef(new SessionEpoch());
 const statusRequestSequence=useRef(new LatestRequest());
 const loadSequence=useRef(new LatestRequest());
 const handleNativeLockRef=useRef<(event:VaultLockedEvent)=>void>(()=>{});
 const refreshSessionRef=useRef<(loadIfNeeded:boolean)=>Promise<void>>(async()=>{});
 const clearUnlockedWorkspaceRef=useRef<()=>void>(()=>{});
 const setLedger=(next:SetStateAction<Ledger|null>)=>{const value=typeof next==='function'?(next as (value:Ledger|null)=>Ledger|null)(ledgerRef.current):next;ledgerRef.current=value;setLedgerState(value);};
 const setVaultStatus=(next:SetStateAction<VaultStatus|null>)=>{const value=typeof next==='function'?(next as (value:VaultStatus|null)=>VaultStatus|null)(vaultStatusRef.current):next;vaultStatusRef.current=value;setVaultStatusState(value);};
 const browserPreview=Boolean(vaultStatus?.browser_preview);const vaultUnlocked=Boolean(vaultStatus?.unlocked);const vaultGeneration=vaultStatus?.generation;
 useEffect(()=>{if(isTauri())getVersion().then(setAppVersion).catch(()=>{});},[]);
 useEffect(()=>{
  let alive=true;const unlisten:(()=>void)[]=[];
  const init=async()=>{
   if(isTauri()){
    const [locked,active]=await Promise.all([
     listen<VaultLockedEvent>('vault-locked',event=>{if(alive)handleNativeLockRef.current(event.payload);}),
     listen<VaultSessionActiveEvent>('vault-session-active',()=>{if(alive)void refreshSessionRef.current(false).catch(()=>{});}),
    ]);
    if(!alive){locked();active();return;}
    unlisten.push(locked,active);
   }
   if(!alive)return;
   await refreshSessionRef.current(true);
  };
  void init().catch(e=>{if(alive)setLoadError(String(e));});
  return()=>{alive=false;for(const stop of unlisten)stop();statusRequestSequence.current.invalidate();loadSequence.current.invalidate();sessionRef.current.invalidatePendingUiWork();};
 },[]);
 useEffect(()=>{
  if(!ledger||vaultGeneration===undefined||(!browserPreview&&!vaultUnlocked))return;
  if(skipNextSave.current){skipNextSave.current=false;return;}
  const ticket=browserPreview?null:sessionRef.current.capture();
  if(!browserPreview&&!ticket)return;
  setSaved(false);const snapshot=ledger;const generation=ticket?.generation??vaultGeneration;
  const current=()=>browserPreview||sessionRef.current.isCurrent(ticket);
  saveQueue.current=saveQueue.current.catch(()=>{}).then(async()=>{
   if(!current())throw new Error('stale session');
   await saveLedger(snapshot,generation);
  }).then(()=>{if(current()){setSaved(true);setSaveError('');}}).catch(e=>{if(current()&&(e as Error).message!=='stale session')setSaveError('Could not save changes. Export a backup before closing.');});
 },[ledger,browserPreview,vaultUnlocked,vaultGeneration]);
 useEffect(()=>{if(!toast)return;const id=setTimeout(()=>setToast(''),4500);return()=>clearTimeout(id);},[toast]);
 useEffect(()=>{
  if(!isTauri()||!vaultStatus?.unlocked||!vaultStatus.session_active)return;
  const generation=vaultStatus.generation;let lastPing=0;
  const activity=(event:Event)=>{
   if(!event.isTrusted||!sessionRef.current.isGenerationCurrent(generation)||!sessionRef.current.capture())return;
   const now=performance.now();if(!shouldSendActivityPing(event.isTrusted,now,lastPing))return;lastPing=now;
   void vaultActivity(generation).catch(()=>{void refreshSessionRef.current(false).catch(()=>{});});
  };
  const events=['keydown','pointerdown','wheel','touchstart'];
  for(const name of events)window.addEventListener(name,activity,{passive:true});
  return()=>{for(const name of events)window.removeEventListener(name,activity);};
 },[vaultStatus?.generation,vaultStatus?.session_active,vaultStatus?.unlocked]);
 useEffect(()=>{
  const generation=vaultStatus?.generation;
  if(!isTauri()||generation===undefined||!vaultStatus?.unlocked||!vaultStatus.session_active)return;
  let alive=true;let inFlight=false;
  const hideUntilVerified=(ticket:{generation:number;epoch:number})=>{
   if(!alive||!sessionRef.current.isCurrent(ticket))return false;
   statusRequestSequence.current.invalidate();sessionRef.current.invalidatePendingUiWork();setSuspendedUi(true);clearUnlockedWorkspaceRef.current();return true;
  };
  const poll=async()=>{
   if(!alive||inFlight||document.visibilityState!=='visible')return;
   const ticket=sessionRef.current.capture();if(!ticket||ticket.generation!==generation)return;
   inFlight=true;let timedOut=false;
   const timeout=setTimeout(()=>{timedOut=hideUntilVerified(ticket);if(timedOut)void refreshSessionRef.current(false).catch(()=>{});},5000);
   try {
    const snapshot=await getVaultSessionSnapshot();
    if(!alive)return;
    if(timedOut){await refreshSessionRef.current(false).catch(()=>{});return;}
    if(!sessionRef.current.isCurrent(ticket))return;
    const result=sessionRef.current.reconcile(snapshot);
    if(!result.accepted)return;
    if(result.invalidated||snapshot.generation!==ticket.generation||!snapshot.unlocked||!snapshot.session_active){
     setSuspendedUi(true);clearUnlockedWorkspaceRef.current();await refreshSessionRef.current(false).catch(()=>{});
    }
   } catch {
    if(hideUntilVerified(ticket))await refreshSessionRef.current(false).catch(()=>{});
   } finally {clearTimeout(timeout);inFlight=false;}
  };
  void poll();const interval=setInterval(()=>void poll(),2000);
  return()=>{alive=false;clearInterval(interval);};
 },[vaultStatus?.generation,vaultStatus?.session_active,vaultStatus?.unlocked]);
 useEffect(()=>{
  if(!isTauri())return;
  const reconcile=()=>{if(document.visibilityState==='visible')void refreshSessionRef.current(false).catch(()=>{});};
  const visibility=()=>{if(document.visibilityState==='hidden')setSuspendedUi(true);else reconcile();};
  document.addEventListener('visibilitychange',visibility);window.addEventListener('focus',reconcile);window.addEventListener('pageshow',reconcile);
  return()=>{document.removeEventListener('visibilitychange',visibility);window.removeEventListener('focus',reconcile);window.removeEventListener('pageshow',reconcile);};
 },[]);
 useEffect(()=>{const fn=(e:KeyboardEvent)=>{if(e.key==='Escape'){setModal(null);setSelected(null);} if((e.metaKey||e.ctrlKey)&&e.key==='k'){e.preventDefault();document.getElementById('search')?.focus();}};document.addEventListener('keydown',fn);return()=>document.removeEventListener('keydown',fn);},[]);
 useEffect(()=>{ if(!modal&&!selected)return; const prior=document.activeElement as HTMLElement|null; const dialog=document.querySelector<HTMLElement>('[role="dialog"]'); const selectors='button, input, select, textarea, [tabindex="0"]'; const focusable=()=>Array.from(dialog?.querySelectorAll<HTMLElement>(selectors)||[]).filter(el=>!el.hasAttribute('disabled')); focusable()[0]?.focus(); const trap=(e:KeyboardEvent)=>{if(e.key!=='Tab')return;const els=focusable(); const first=els[0],last=els.at(-1);if(e.shiftKey&&document.activeElement===first){e.preventDefault();last?.focus();}else if(!e.shiftKey&&document.activeElement===last){e.preventDefault();first?.focus();}};document.addEventListener('keydown',trap);return()=>{document.removeEventListener('keydown',trap);prior?.focus();}; },[modal,selected]);
 function clearUnlockedWorkspace() { setSelected(null);setModal(null);setError('');setBusy(false);setLocking(false);setQuery('');setAccountFilter('all');setCategoryFilter('all');setHidden(false);setLedger(null);setRecoveryRaw(null);setToast('');setSaved(false);setSaveError('');setLoadError('');if(fileRef.current)fileRef.current.value=''; }
 clearUnlockedWorkspaceRef.current=clearUnlockedWorkspace;
 function applyStatus(status:VaultStatus) {
  if(!status.browser_preview){
   const result=sessionRef.current.reconcile(status);
   if(!result.accepted)return null;
   if(result.invalidated)clearUnlockedWorkspace();
  }
  setVaultStatus(status);
  return status;
 }
 function handleNativeLock(event:VaultLockedEvent) {
  if(!sessionRef.current.lock(event))return;
  statusRequestSequence.current.invalidate();clearUnlockedWorkspace();setLocking(false);
  setVaultStatus(current=>current?{...current,unlocked:false,generation:event.generation,lock_reason:event.reason,session_active:!['sleep','screen-sleep','session-lock','session-switch','session-inactive'].includes(event.reason)}:current);
  void refreshSession(false).catch(()=>{});
 }
 async function refreshSession(loadIfNeeded:boolean) {
  const request=statusRequestSequence.current.start();
  const status=await getVaultStatus();
  if(!statusRequestSequence.current.isCurrent(request))return;
  const accepted=applyStatus(status);
  if(!accepted)return;
  if(status.browser_preview||status.unlocked&&status.session_active){
   const needsLoad=!ledgerRef.current||!status.browser_preview&&(!vaultStatusRef.current||vaultStatusRef.current.generation!==status.generation);
   if((loadIfNeeded||!ledgerRef.current)&&needsLoad){
    const ticket=status.browser_preview?null:sessionRef.current.capture();
    if(!status.browser_preview&&!ticket)return;
    const load=loadSequence.current.start();const current=()=>loadSequence.current.isCurrent(load)&&(status.browser_preview||sessionRef.current.isCurrent(ticket));
    setLoadError('');
    try {
     await applyIfCurrent(loadLedger(ticket?.generation??status.generation),current,(data)=>{skipNextSave.current=Boolean(data);setLedger(data||demoLedger());});
    } catch(e) { if(current()){if(e instanceof LedgerRecoveryRequired)setRecoveryRaw(e.raw);else setLoadError(String(e));} }
   }
  }
  setSuspendedUi(false);
 }
 handleNativeLockRef.current=handleNativeLock;
 refreshSessionRef.current=refreshSession;
 async function completeUnlock(generation:number) {
  const attempt=sessionRef.current.captureUnlock(generation);
  if(!attempt)return;
  const request=statusRequestSequence.current.start();
  const status=await getVaultStatus();
  if(!statusRequestSequence.current.isCurrent(request)||!sessionRef.current.isCurrent(attempt,false))return;
  const accepted=applyStatus(status);
  if(!accepted||status.generation!==generation||!status.unlocked||!status.session_active||!sessionRef.current.isCurrent(attempt,false))return;
  const ticket=sessionRef.current.capture();
  if(!ticket)return;
  setLoadError('');
  const load=loadSequence.current.start();const current=()=>loadSequence.current.isCurrent(load)&&sessionRef.current.isCurrent(ticket);
  try {await applyIfCurrent(loadLedger(generation),current,(data)=>{skipNextSave.current=true;setLedger(data);});} catch(e) {if(!current())return;if(e instanceof LedgerRecoveryRequired)setRecoveryRaw(e.raw);else throw e;}
 }
 async function changeBiometric(enabled:boolean) { const ticket=sessionRef.current.capture();if(!ticket)return;try { await setVaultBiometric(enabled,ticket.generation);if(!sessionRef.current.isCurrent(ticket))return;await refreshSession(false);if(sessionRef.current.isCurrent(ticket))notify(enabled?'Touch ID can unlock this vault.':'Touch ID unlocking is off.'); } catch(e) { if(sessionRef.current.isCurrent(ticket))notify((e as Error).message||'Could not update Touch ID. Your passphrase still works.'); } }
 function captureUiWork() { const browser=vaultStatusRef.current?.browser_preview===true;const ticket=browser?null:sessionRef.current.capture();return {ticket,current:()=>browser||sessionRef.current.isCurrent(ticket)}; }
 async function lockSession() {
  const ticket=sessionRef.current.capture();const currentLedger=ledgerRef.current;if(!currentLedger||!ticket)return;
  setLocking(true);
  try {
   const completed=await lockAfterSaves(()=>sessionRef.current.isCurrent(ticket),saveQueue.current,()=>{
    const latest=ledgerRef.current;if(!latest||!sessionRef.current.isCurrent(ticket))return Promise.reject(new Error('The vault locked before the final save.'));
    return saveLedger(latest,ticket.generation);
   },()=>lockVault(ticket.generation),()=>{
    if(!sessionRef.current.lock({generation:ticket.generation+1,reason:'manual'}))return;
    statusRequestSequence.current.invalidate();clearUnlockedWorkspace();setLocking(false);
    setVaultStatus(current=>current?{...current,unlocked:false,generation:ticket.generation+1,lock_reason:'manual'}:current);
   });
   if(!completed){setLocking(false);return;}
   setSaveError('');setLocking(false);
   await refreshSession(false);
  } catch(e) {
   setLocking(false);
   if(!sessionRef.current.isCurrent(ticket)){return;}
   try { await refreshSession(false); }
   catch {
    statusRequestSequence.current.invalidate();sessionRef.current.invalidatePendingUiWork();clearUnlockedWorkspace();setVaultStatus(null);setLoadError('Could not confirm whether the vault is locked. Restart GeldApp and check before continuing.');return;
   }
   const confirmed=vaultStatusRef.current;
   if(!sessionRef.current.isCurrent(ticket)||!confirmed||confirmed.generation!==ticket.generation||!confirmed.unlocked||!confirmed.session_active)return;
   setSaveError('The vault is still unlocked. Review any unsaved changes before trying again.');notify((e as Error).message||'Could not complete the lock. The vault is still unlocked.');
  }
 }
 const tx=useMemo(()=>ledger?.transactions.filter(t=>(accountFilter==='all'||t.accountId===accountFilter)&&(categoryFilter==='all'||t.category===categoryFilter)&&t.date.startsWith(month)&&`${t.merchant} ${t.note} ${t.category}`.toLowerCase().includes(query.toLowerCase())).sort((a,b)=>b.date.localeCompare(a.date)) || [],[ledger,query,accountFilter,categoryFilter,month]);
 if(loadError)return <div className="loading"><LockKeyhole/><h1>Your data needs attention.</h1><p>GeldApp could not read the saved ledger. It has been left untouched.</p><code>{loadError}</code></div>;
 if(suspendedUi&&isTauri())return <div className="loading"><LockKeyhole/><h1>Securing your workspace.</h1><p>Checking vault status before showing your data.</p></div>;
 if(!vaultStatus)return <div className="loading"><span className="brand-symbol">g</span><p>Making room for clarity…</p></div>;
 if(!vaultStatus.browser_preview&&!vaultStatus.unlocked)return <VaultGate status={vaultStatus} onUnlocked={completeUnlock} isGenerationCurrent={generation=>sessionRef.current.isGenerationCurrent(generation)} reconcileStatus={()=>refreshSession(false)}/>;
 if(recoveryRaw!==null){const work=captureUiWork();if(!vaultStatus.browser_preview&&!work.ticket)return <div className="loading"><LockKeyhole/><h1>Securing your workspace.</h1></div>;const restored=(data:Ledger)=>{if(!work.current())return;loadSequence.current.invalidate();skipNextSave.current=true;setLedger(data);setRecoveryRaw(null);};return vaultStatus.browser_preview?<BrowserRecovery raw={recoveryRaw} onRestored={restored}/>:<Recovery raw={recoveryRaw} generation={work.ticket!.generation} isCurrent={work.current} onRestored={restored} onLock={async()=>{if(!work.current())return;await lockVault(work.ticket!.generation);if(!work.current())return;sessionRef.current.lock({generation:work.ticket!.generation+1,reason:'manual'});statusRequestSequence.current.invalidate();clearUnlockedWorkspace();setVaultStatus(current=>current?{...current,unlocked:false,generation:work.ticket!.generation+1,lock_reason:'manual'}:current);await refreshSession(false);}}/>;}
 if(!ledger)return <div className="loading"><span className="brand-symbol">g</span><p>Making room for clarity…</p></div>;
 const monthTx=ledger.transactions.filter(t=>t.date.startsWith(month));
 const income=monthTx.filter(t=>t.amount>0&&t.category!=='Transfers').reduce((s,t)=>s+t.amount,0);
 const spending=-monthTx.filter(t=>t.amount<0&&t.category!=='Transfers').reduce((s,t)=>s+t.amount,0);
 const total=ledger.accounts.reduce((s,a)=>s+a.balance,0);
 const display=(n:number,decimals=true)=>hidden?'••••••':money(n,decimals);
 const biometricDefaultGroup=defaultDataProtectionGroupDeclared(vaultStatus.biometric_signing_entitlements);
 const monthTitle=new Date(month+'-01T12:00:00').toLocaleDateString('en',{month:'long',year:'numeric'});
 const notify=(message:string)=>setToast(message);
 const open=(type:Modal)=>{setError('');setModal(type);};
 const navigate=(p:Page)=>{setPage(p);setQuery('');setAccountFilter('all');setCategoryFilter('all');};
 const spent=(category:Category)=>-monthTx.filter(t=>t.category===category&&t.amount<0).reduce((s,t)=>s+t.amount,0);
 const replaceLedger=(candidate:Ledger)=>{try {serializeLedger(candidate);} catch(e) {throw new Error(`Cannot save this change: ${(e as Error).message} Check the ledger limits (text fields: 4,096 UTF-8 bytes).`);} setLedger(candidate);};
 function editSelected(updated:Transaction) { try {replaceLedger({...ledger!,transactions:ledger!.transactions.map(t=>t.id===updated.id?updated:t)});setSelected(updated);setError('');} catch(e) {setToast('');setError((e as Error).message);} }
 const months=Array.from(new Set([today().slice(0,7), ...ledger.transactions.map(t=>t.date.slice(0,7))])).sort().reverse();
 function addRecord(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();if(!ledger)return;setError('');const f=new FormData(event.currentTarget);const get=(k:string)=>String(f.get(k)||'').trim();
  try {
   if(modal==='account') { const balance=parseMoney(get('balance')); const account:Account={id:crypto.randomUUID(),name:get('name'),bank:get('bank')||'Manual account',kind:get('kind') as Account['kind'],iban:get('iban'),balance,color:['mint','peach','lilac','blue'][ledger.accounts.length%4]};replaceLedger({...ledger,accounts:[...ledger.accounts,account]});notify('Manual account added.'); }
   if(modal==='transaction') {const amount=parseMoney(get('amount')); if(!amount)throw new Error('Amount must be non-zero.');const accountId=get('account');const t:Transaction={id:crypto.randomUUID(),accountId,merchant:get('merchant'),note:get('note'),date:get('date'),amount,category:get('category') as Category};replaceLedger({...ledger,transactions:[t,...ledger.transactions],accounts:ledger.accounts.map(a=>a.id===accountId?{...a,balance:a.balance+amount}:a)});setMonth(t.date.slice(0,7));notify('Transaction recorded.');}
   if(modal==='payment') {const amount=parseMoney(get('amount'));if(amount<=0)throw new Error('Payment amount must be positive.');if(!validIban(get('iban')))throw new Error('Enter a valid IBAN, including its check digits.');replaceLedger({...ledger,drafts:[...ledger.drafts,{id:crypto.randomUUID(),accountId:get('account'),recipient:get('recipient'),iban:get('iban').replace(/\s/g,'').toUpperCase(),amount,reference:get('reference')}]});notify('Payment draft saved. No money has been sent.');}
   if(modal==='budget') {const limit=parseMoney(get('limit'));if(limit<=0)throw new Error('Budget must be positive.');const category=get('category') as Category;replaceLedger({...ledger,budgets:[...ledger.budgets.filter(b=>b.category!==category),{id:crypto.randomUUID(),category,limit}]});notify('Monthly budget saved.');}
   setModal(null);
  }catch(e){setToast('');setError((e as Error).message);}
 }
 async function importFile(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();const snapshot=ledgerRef.current;if(!snapshot)return;const work=captureUiWork();if(!work.current())return;setBusy(true);setError('');const f=new FormData(event.currentTarget);let raw='';let password='';const file=fileRef.current?.files?.[0];f.delete('file');
  try {
   if(!file)throw new Error('Choose a file first.');const max=modal==='restore'?MAX_BACKUP_BYTES:MAX_CSV_BYTES;if(file.size>max)throw new Error(modal==='restore'?'Choose an encrypted backup smaller than 42 MB.':'Choose a CSV file smaller than 15 MB.');
   raw=await readUtf8File(file);if(!work.current())return;
   if(modal==='restore'){
    password=String(f.get('password'));f.delete('password');const restored=await decryptBackup(raw,password);raw='';password='';if(!work.current())return;
    replaceLedger(restored);notify('Backup restored.');
   }else{
    const result=importTransactions(snapshot,parseCsv(raw,String(f.get('account'))));if(!work.current())return;
    raw='';
    replaceLedger(result.ledger);notify(`${result.added} transactions imported. Duplicates skipped.`);
   }
   setModal(null);
  }catch(e){raw='';password='';if(work.current()){setToast('');setError((e as Error).message);}}
  finally{raw='';password='';if(work.current())setBusy(false);}
 }
 async function restoreJson(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();const snapshot=ledgerRef.current;const work=captureUiWork();const file=fileRef.current?.files?.[0];if(!snapshot||!work.current())return;setBusy(true);setError('');
  try {
   if(!file||!file.size)throw new Error('Choose a corrected JSON file.');
   if(file.size>MAX_LEDGER_BYTES)throw new Error('Ledger exceeds 30 MB.');
   const [text,expected]=await Promise.all([readUtf8File(file),isTauri()?invoke<string|null>('load_ledger',{generation:work.ticket!.generation}):Promise.resolve(localStorage.getItem('geldapp.ledger.v1'))]);
   if(expected===null)throw new Error('The saved workspace is unavailable.');
   const restored=validateLedger(parseStrictJson(text));const data=serializeLedger(restored);
   if(!work.current()||ledgerRef.current!==snapshot)return;
   const operation=saveQueue.current.catch(()=>{}).then(async()=>{
    if(!work.current()||ledgerRef.current!==snapshot)throw new Error('The workspace changed. Review it before restoring.');
    if(isTauri()){
     const generation=work.ticket!.generation;
     if(!work.current()||ledgerRef.current!==snapshot)throw new Error('The workspace changed. Review it before restoring.');
     await invoke('restore_corrected_ledger',{generation,data,expected});
    }else{
     if(ledgerRef.current!==snapshot)throw new Error('The workspace changed. Review it before restoring.');
     await restoreBrowserLedger(restored,expected);
    }
   });
   saveQueue.current=operation;await operation;
   if(!work.current())return;skipNextSave.current=true;setLedger(restored);setModal(null);notify('Corrected ledger restored.');
  }catch(e){if(work.current())setError((e as Error).message||String(e));}finally{if(work.current())setBusy(false);}
 }
 async function backup(event:FormEvent<HTMLFormElement>) {event.preventDefault();const snapshot=ledgerRef.current;const work=captureUiWork();if(!snapshot||!work.current())return;setBusy(true);setError('');let password='';let confirmation='';const f=new FormData(event.currentTarget);try{password=String(f.get('password'));confirmation=String(f.get('confirm'));f.delete('password');f.delete('confirm');if(password!==confirmation)throw new Error('Passphrases do not match.');const encrypted=await encryptBackup(snapshot,password);password='';confirmation='';if(!work.current())return;download(`GeldApp-${today()}.geld`,encrypted);setModal(null);notify('Encrypted backup downloaded. Keep your passphrase safe.');}catch(e){password='';confirmation='';if(work.current())setError((e as Error).message);}finally{password='';confirmation='';if(work.current())setBusy(false);}}
 function transactionList(list:Transaction[],compact=false) {return <div className="transaction-list">{!list.length?<div className="empty"><Search size={30}/><h3>No transactions here.</h3><p>Try another month or filter, or import your first CSV.</p><button className="button secondary" onClick={()=>open('import')}>Import transactions</button></div>:<><div className="table-head"><span>TRANSACTION</span><span>CATEGORY</span><span>AMOUNT</span></div>{list.slice(0,compact?5:500).map(t=><button className="transaction" key={t.id} onClick={()=>{setSelected(t);setError('');}}><span className="merchant"><CategoryIcon category={t.category}/><span><strong>{t.merchant}</strong><small>{new Date(t.date+'T12:00:00').toLocaleDateString('en-GB',{day:'numeric',month:'short'})} <span className="dot">·</span> {ledger!.accounts.find(a=>a.id===t.accountId)?.name}</small></span></span><span className="category-chip">{t.category}</span><strong className={t.amount>0?'positive':''}>{t.amount>0?'+':''}{display(t.amount)}</strong></button>)}{!compact&&list.length>500&&<p className="muted">Showing 500 of {list.length} results. Narrow your search to see more.</p>}</>}</div>}
 function budgetCard(full=false){return <section className="panel budget-panel"><div className="section-heading"><div><h2>{full?'Monthly budgets':'A little room to live'}</h2><p>{full?`Your plan for ${monthTitle}`:'Your budgets, looking good.'}</p></div><button className="icon-button" aria-label="Add or edit budget" onClick={()=>open('budget')}><Plus size={19}/></button></div><div className="budget-items">{ledger!.budgets.map(b=>{const amount=spent(b.category),percent=Math.min(100,amount/b.limit*100);return <button key={b.id} className="budget-item" onClick={()=>{setCategoryFilter(b.category);setPage('Transactions');}}><div className="budget-label"><span>{b.category}</span><span><strong>{display(amount,false)}</strong> <span className="muted">/ {display(b.limit,false)}</span></span></div><div className={`progress ${categoryColors[b.category]}`}><span style={{width:`${percent}%`}}/></div>{full&&<small className={amount>b.limit?'negative':'muted'}>{amount>b.limit?`${display(amount-b.limit)} over budget`:`${display(b.limit-amount)} left this month`}</small>}</button>;})}{!ledger!.budgets.length&&<p className="muted">Set a monthly budget to give your spending some direction.</p>}</div>{!full&&<button className="text-button budget-link" onClick={()=>navigate('Budgets')}>All budgets <ArrowRight size={16}/></button>}</section>}
 const accountSelect=<select name="account" required defaultValue={accountFilter==='all'?ledger.accounts[0]?.id:accountFilter}>{ledger.accounts.map(a=><option value={a.id} key={a.id}>{a.name} · {a.bank}</option>)}</select>;
 return <div className="app-shell" inert={locking}>
  <aside className="sidebar" inert={Boolean(modal||selected)}><a className="brand" href="#" onClick={e=>{e.preventDefault();navigate('Overview');}}><img className="brand-symbol" src="/geldapp-mark.svg" alt=""/>GeldApp<span className="brand-period">.</span></a><div className="workspace-label">YOUR LITTLE FINANCIAL WORLD</div><nav aria-label="Main navigation">{([{name:'Overview',icon:LayoutDashboard},{name:'Transactions',icon:ArrowLeftRight},{name:'Accounts',icon:Wallet},{name:'Budgets',icon:ChartNoAxesCombined},{name:'Payments',icon:ArrowUpRight}] as const).map(item=><button key={item.name} aria-label={item.name} className={`nav-item ${page===item.name?'active':''}`} onClick={()=>navigate(item.name)}><item.icon size={19}/><span>{item.name}</span>{item.name==='Payments'&&ledger.drafts.length>0&&<span className="nav-count">{ledger.drafts.length}</span>}{page===item.name&&<span className="nav-active-dot"/>}</button>)}</nav><div className="sidebar-accounts"><div className="sidebar-section-title">MY ACCOUNTS<button className="icon-button" aria-label="Add account" onClick={()=>open('account')}><Plus size={15}/></button></div>{ledger.accounts.map(a=><button className="sidebar-account" key={a.id} onClick={()=>{setPage('Transactions');setAccountFilter(a.id);setCategoryFilter('all');}}><span className={`account-dot ${a.color}`}/><span>{a.name}</span><ChevronRight size={13}/></button>)}</div><div className="sidebar-bottom"><div className="local-note"><span className="local-note-icon"><ShieldCheck size={20}/></span><strong>Yours. Always.</strong><p>Your money story stays<br/>on this device.</p><span className="local-tag"><span/> Local-first prototype</span></div><button className={`nav-item ${page==='Settings'?'active':''}`} onClick={()=>navigate('Settings')}><Settings size={19}/>Settings</button><button className="profile" onClick={()=>navigate('Settings')}><span className="avatar">M</span><span><strong>My workspace</strong><small>Personal · Demo data</small></span><ChevronDown size={15}/></button></div></aside>
  <main inert={Boolean(modal||selected)}><header className="topbar"><div className="breadcrumb">My workspace <ChevronRight size={13}/><span>{page}</span></div><div className="topbar-right"><span className="demo-pill">DEMO WORKSPACE</span><span className="save-status"><span/>{saveError?'Save failed':saved?'Saved on this device':'Saving…'}</span><button className="icon-button help" aria-label="About GeldApp" onClick={()=>navigate('Settings')}><CircleHelp size={19}/></button></div></header>
  {saveError&&<div role="alert" className="error-banner">{saveError}</div>}
  <div className="page-content"><div className="page-heading"><div><div className="eyebrow">{page==='Overview'?'LESS GUESSWORK. MORE LIVING.':'YOUR MONEY, WITH CLARITY.'}</div><h1>{page==='Overview'?'A little more clarity.':page==='Budgets'?'Make room for what matters.':page==='Accounts'?'All together. All yours.':page==='Payments'?'Ready when you are.':page==='Settings'?'Make yourself at home.':'The everyday, in detail.'}</h1><p>{page==='Overview'?"Your money at a glance. And a little peace of mind.":page==='Transactions'?'Every coffee, every payday, every little thing.':page==='Accounts'?'One calm place for your financial world.':page==='Budgets'?'A thoughtful plan. A little breathing room.':page==='Payments'?'Prepare your next payment. Bank connections are coming later.':'Your workspace, your data, your control.'}</p></div><div className="heading-actions">{page!=='Settings'&&<label className="month-picker"><select aria-label="Select month" value={month} onChange={e=>setMonth(e.target.value)}>{months.map(m=><option key={m} value={m}>{new Date(m+'-01T12:00:00').toLocaleDateString('en',{month:'long',year:'numeric'})}</option>)}</select><ChevronDown size={14}/></label>}<button className="button primary" onClick={()=>open(page==='Accounts'?'account':page==='Budgets'?'budget':page==='Transactions'?'transaction':page==='Settings'?'backup':'payment')}><Plus size={17}/>{page==='Accounts'?'Add account':page==='Budgets'?'Set budget':page==='Transactions'?'Add transaction':page==='Settings'?'Create backup':'New payment'}</button></div></div>
  {page==='Overview'&&<>
   <div className="summary-grid"><section className="balance-card"><div className="balance-top"><span>Total balance</span><button className="icon-button" aria-label={hidden?'Show balances':'Hide balances'} onClick={()=>setHidden(!hidden)}>{hidden?<EyeOff size={17}/>:<Eye size={17}/>}</button></div><div className="total-balance">{display(total)}</div><div className="balance-bottom"><span className="balance-caption">Across {ledger.accounts.length} accounts</span><span className="balance-art" aria-hidden="true">✳</span></div></section><section className="stat-card"><span className="stat-icon mint"><ArrowDownLeft size={22}/></span><div className="stat-label">Money in</div><div className="stat-value">{display(income)}</div><div className="stat-foot"><span className="positive"><ArrowDownLeft size={13}/> Income</span><span>this month</span></div></section><section className="stat-card"><span className="stat-icon peach"><ArrowUpRight size={22}/></span><div className="stat-label">Money out</div><div className="stat-value">{display(spending)}</div><div className="stat-foot"><span className="spending-text">Everyday spending</span><span>this month</span></div></section><section className="stat-card"><span className="stat-icon lilac"><Sparkles size={21}/></span><div className="stat-label">Left to grow</div><div className="stat-value">{display(income-spending)}</div><div className="stat-foot"><span className="positive">{income?Math.round((income-spending)/income*100):0}% of income</span><span>this month</span></div></section></div>
   <div className="overview-middle"><section className="panel cashflow-panel"><div className="section-heading"><div><h2>A sense of your flow</h2><p>A bigger picture of what comes in and goes out.</p></div><label className="small-select"><select aria-label="Cash flow range" value={chartRange} onChange={e=>setChartRange(e.target.value)}><option>6 months</option><option>3 months</option></select><ChevronDown size={13}/></label></div><div className="chart-legend"><span><i className="income-key"/>Money in</span><span><i className="expense-key"/>Money out</span></div><Cashflow ledger={ledger} month={month} count={chartRange==='6 months'?6:3} hidden={hidden}/></section>{budgetCard()}</div>
   <div className="overview-bottom"><section className="panel recent-panel"><div className="section-heading"><div><h2>The latest little things</h2><p>Your recent activity, all in one place.</p></div><button className="text-button" onClick={()=>navigate('Transactions')}>All transactions <ArrowRight size={16}/></button></div>{transactionList(tx,true)}</section><section className="accounts-panel"><div className="section-heading"><h2>Your pockets</h2><button className="icon-button" aria-label="View all accounts" onClick={()=>navigate('Accounts')}><ArrowUpRight size={19}/></button></div>{ledger.accounts.map(a=><button className="pocket" key={a.id} onClick={()=>{setPage('Transactions');setAccountFilter(a.id);}}><span className={`bank-logo ${a.color}`}>{a.bank==='N26'?'N26':a.bank==='ING'?'ing':a.kind==='Cash'?<Wallet size={20}/>:a.bank.slice(0,2)}</span><span className="pocket-name"><strong>{a.name}</strong><small>{a.bank} · {a.kind}</small></span><strong>{display(a.balance)}</strong></button>)}<button className="add-account" onClick={()=>open('account')}><Plus size={16}/>Add an account</button><div className="pockets-foot"><LockKeyhole size={13}/> A home for every euro.</div></section></div>
   <div className="page-footer"><span className="footer-flower">✳</span>A good day to feel good about your money.<span>Made for a little more peace of mind.</span></div>
  </>}
  {page==='Transactions'&&<section className="panel full-panel"><div className="transaction-toolbar"><label className="search-box"><Search size={18}/><input id="search" aria-label="Search transactions" placeholder="Search transactions…" value={query} onChange={e=>setQuery(e.target.value)}/><kbd>⌘ K</kbd></label><div className="filter-controls"><SlidersHorizontal size={17}/><select aria-label="Filter account" value={accountFilter} onChange={e=>setAccountFilter(e.target.value)}><option value="all">All accounts</option>{ledger.accounts.map(a=><option key={a.id} value={a.id}>{a.name}</option>)}</select><select aria-label="Filter category" value={categoryFilter} onChange={e=>setCategoryFilter(e.target.value)}><option value="all">All categories</option>{categories.map(c=><option key={c}>{c}</option>)}</select><button className="icon-button" aria-label="Import CSV" onClick={()=>open('import')}><Upload size={18}/></button><button className="icon-button" aria-label="Export filtered CSV" onClick={()=>{const work=captureUiWork();if(!work.current())return;const csv=exportCsv(tx);if(!work.current())return;download('GeldApp-transactions.csv',csv,'text/csv');notify('Filtered transactions exported.');}}><Download size={18}/></button></div></div><div className="result-summary"><span>{tx.length} transactions · {monthTitle}</span><span>Total <strong>{display(tx.reduce((s,t)=>s+t.amount,0))}</strong></span></div>{transactionList(tx)}</section>}
  {page==='Accounts'&&<><div className="accounts-grid">{ledger.accounts.map(a=><section className={`account-card ${a.color}`} key={a.id}><div className="account-card-top"><span className="account-bank">{a.bank}</span><span className="tag">Manual account</span></div><h2>{a.name}</h2><p>{a.kind}</p><div className="account-card-value">{display(a.balance)}</div><div className="account-card-bottom"><span>{a.iban?`•••• ${a.iban.replace(/\s/g,'').slice(-4)}`:'Offline · EUR'}</span><button aria-label={`View ${a.name} transactions`} onClick={()=>{setAccountFilter(a.id);setPage('Transactions');}}><ArrowUpRight size={21}/></button></div></section>)}</div><div className="info-strip"><Landmark size={23}/><div><strong>A starting point for your real world.</strong><p>Accounts are manual in this version. Import a CSV or record transactions to update their balances.</p></div><button className="button secondary" onClick={()=>open('import')}><Upload size={16}/>Import CSV</button></div></>}
  {page==='Budgets'&&<div className="budgets-layout">{budgetCard(true)}<section className="panel spending-panel"><div className="section-heading"><div><h2>Where it all goes</h2><p>{monthTitle} · Spending by category</p></div></div><div className="spending-total"><small>Total spent</small><strong>{display(spending)}</strong></div>{categories.filter(c=>spent(c)>0&&c!=='Transfers').sort((a,b)=>spent(b)-spent(a)).map(c=><div className="spending-row" key={c}><CategoryIcon category={c}/><span>{c}</span><strong>{display(spent(c))}</strong><small>{spending?Math.round(spent(c)/spending*100):0}%</small></div>)}{spending===0&&<p className="muted">No spending recorded this month.</p>}</section></div>}
  {page==='Payments'&&<section className="panel full-panel"><div className="section-heading"><div><h2>Your payment drafts</h2><p>Prepare now. Connect your bank later.</p></div><span className="tag">Drafts only</span></div><div className="notice"><ShieldCheck size={18}/><span>GeldApp cannot send payments yet. Drafts do not change account balances.</span></div>{ledger.drafts.length?ledger.drafts.map(d=><div className="draft" key={d.id}><span className="merchant-icon mint"><ArrowUpRight size={20}/></span><div><strong>{d.recipient}</strong><small>{d.iban} · {d.reference||'No reference'}</small></div><strong>{display(d.amount)}</strong><button className="icon-button" aria-label={`Delete draft for ${d.recipient}`} onClick={()=>{try {replaceLedger({...ledger,drafts:ledger.drafts.filter(x=>x.id!==d.id)});notify('Draft deleted.');} catch(e) {notify((e as Error).message);}}}><X size={17}/></button></div>):<div className="empty payment-empty"><div className="empty-illustration"><ArrowUpRight size={44}/><span>✳</span></div><h2>Good things start with a plan.</h2><p>Save a recipient, amount, and reference.<br/>Your next payment will be ready when you are.</p><button className="button primary" onClick={()=>open('payment')}><Plus size={17}/>Create your first draft</button></div>}</section>}
  {page==='Settings'&&<div className="settings-grid"><section className="panel settings-card vault-security-card"><span className="settings-icon mint"><LockKeyhole/></span><h2>Your encrypted vault.</h2><p>{vaultStatus.browser_preview?'Browser preview stores data in local storage without encryption.':'Your ledger is encrypted at rest with a key protected by your passphrase.'}</p><div className="setting-row"><span>Vault</span><strong>{vaultStatus.browser_preview?'Browser preview · unencrypted':'Encrypted on this device'}</strong></div>{!vaultStatus.browser_preview&&<><div className="setting-row"><span>Biometric unlock</span><strong>{vaultStatus.biometric_enabled?'On':'Off'}</strong></div><div className="settings-actions"><button className="button secondary" disabled={(!vaultStatus.biometric_available&&!vaultStatus.biometric_enabled)||(!vaultStatus.biometric_enabled&&biometricDefaultGroup===false)} onClick={()=>changeBiometric(!vaultStatus.biometric_enabled)}>{vaultStatus.biometric_enabled?'Turn off Touch ID':'Enable Touch ID'}</button>{vaultStatus.biometric_supported&&!vaultStatus.biometric_enabled&&<button className="button secondary" onClick={()=>changeBiometric(false)}><LockKeyhole size={16}/>Remove saved Touch ID key</button>}{vaultStatus.biometric_supported&&!vaultStatus.biometric_enabled&&<small className="muted">Use this if Touch ID setup failed and a saved key may remain.</small>}<button className="button secondary" onClick={lockSession}><LockKeyhole size={16}/>Lock vault</button></div>{vaultStatus.biometric_enabled&&<small className="muted">Passphrase unlock always remains available. If Touch ID fails, turn it off here to retry removing its protected Keychain key.</small>}{!vaultStatus.biometric_supported&&<small className="muted">Biometric unlocking is unsupported on this platform. Your passphrase still works.</small>}{vaultStatus.biometric_supported&&biometricDefaultGroup===false&&!vaultStatus.biometric_enabled&&<small className="muted">This signed build does not expose a default Data Protection Keychain access group. Touch ID setup is disabled; your passphrase still works.</small>}
{vaultStatus.biometric_supported&&biometricDefaultGroup===null&&!vaultStatus.biometric_enabled&&<small className="muted">The app could not inspect its signing entitlements. Touch ID setup may fail; your passphrase still works.</small>}
{vaultStatus.biometric_supported&&!vaultStatus.biometric_available&&biometricDefaultGroup!==false&&<small className="muted">Touch ID is unavailable on this device or enrollment. Your passphrase still works.</small>}</>}<div className="notice"><ShieldCheck size={18}/><span>Passphrase recovery remains available. Review these remaining plaintext snapshots before manual cleanup: {vaultStatus.legacy_files.length?vaultStatus.legacy_files.join(', '):'none found'}.</span></div></section><section className="panel settings-card"><span className="settings-icon mint"><ShieldCheck/></span><h2>Your data belongs to you.</h2><p>Your records stay on this device. Encrypted backups remain portable with their own passphrase.</p><div className="setting-row"><span>Storage</span><strong>{vaultStatus.browser_preview?'Browser preview':'Encrypted vault'}</strong></div><div className="setting-row"><span>Bank connections</span><strong>Not connected</strong></div><div className="setting-row"><span>Cloud sync</span><strong>Off · planned</strong></div><div className="notice"><LockKeyhole size={18}/><span>Backups are encrypted with your passphrase. Losing it means losing access to that backup.</span></div><div className="settings-actions"><button className="button primary" onClick={()=>open('backup')}><Download size={16}/>Encrypted backup</button><button className="button secondary" onClick={()=>open('restore')}><Upload size={16}/>Restore backup</button></div></section><section className="panel settings-card"><span className="settings-icon lilac"><Sparkles/></span><h2>A calmer kind of banking.</h2><p>GeldApp {appVersion} · A local-first foundation for macOS and Windows. A web companion and bring-your-own-key sync are planned.</p><div className="roadmap-item"><Check size={17}/><span>Accounts, budgets & transaction imports</span></div><div className="roadmap-item"><Check size={17}/><span>Encrypted, portable backups</span></div><div className="roadmap-item muted"><span className="roadmap-dot"/><span>Bank connections</span></div><div className="roadmap-item muted"><span className="roadmap-dot"/><span>Encrypted incremental sync & web client</span></div><div className="settings-actions"><button className="button secondary" onClick={()=>open('import')}><FileText size={16}/>Import transactions</button></div></section></div>}  </div></main>
  {page==='Settings'&&vaultStatus.browser_preview&&!modal&&<section className="panel settings-card"><RecoveryExtractor/></section>}
  {page==='Settings'&&!modal&&<section className="panel settings-card"><h2>Restore corrected JSON</h2><p>Choose a corrected JSON recovery copy. This replaces the current workspace; keep the original recovery copy safe.</p><button className="button secondary" onClick={()=>open('restore-json')}>Restore corrected JSON</button></section>}
  {toast&&<div className="toast" role="status"><CheckCheck size={19}/>{toast}<button aria-label="Dismiss notification" onClick={()=>setToast('')}><X size={15}/></button></div>}
  {(modal||selected)&&<div className="modal-backdrop" onMouseDown={e=>{if(e.target===e.currentTarget&&!busy){setModal(null);setSelected(null);}}}><section className="modal" role="dialog" aria-modal="true" aria-labelledby="dialog-title"><button className="modal-close icon-button" aria-label="Close dialog" disabled={busy} onClick={()=>{setModal(null);setSelected(null);}}><X size={21}/></button>
   {selected?<><CategoryIcon category={selected.category}/><h2 id="dialog-title">{selected.merchant}</h2><p>{selected.note||'A little detail from your day.'}</p><div className={`detail-amount ${selected.amount>0?'positive':''}`}>{display(selected.amount)}</div><div className="setting-row"><span>Date</span><strong>{selected.date}</strong></div><div className="setting-row"><span>Account</span><strong>{ledger.accounts.find(a=>a.id===selected.accountId)?.name}</strong></div><Field label="Category"><select value={selected.category} onChange={e=>editSelected({...selected,category:e.target.value as Category})}>{categories.map(c=><option key={c}>{c}</option>)}</select></Field><Field label="Note"><textarea value={selected.note} onChange={e=>editSelected({...selected,note:e.target.value})}/></Field>{error&&<p className="form-error" role="alert">{error}</p>}<button className="button primary full-width" disabled={Boolean(error)} onClick={()=>{setSelected(null);notify('Transaction updated.');}}>Done <Check size={16}/></button></>:<><span className="modal-symbol">✳</span><h2 id="dialog-title">{modal==='account'?'A new pocket.':modal==='transaction'?'One more little thing.':modal==='payment'?'Plan your next payment.':modal==='budget'?'Give your money a direction.':modal==='import'?'Bring your history along.':modal==='backup'?'A little peace of mind.':'Welcome back, your data.'}</h2><p>{modal==='account'?'Add a manual account to your financial world.':modal==='transaction'?'Record an expense or some good news.':modal==='payment'?'This saves a draft only. No money will be sent.':modal==='budget'?'Set or update a recurring monthly category budget.':modal==='import'?'Import into a manual account. Its balance changes by the sum of new transactions.':modal==='backup'?'Your backup is encrypted on this device before download.':'Restore replaces this workspace with your encrypted backup.'}</p>
   {modal==='restore-json'?<form onSubmit={restoreJson}><Field label="Corrected JSON ledger"><input ref={fileRef} name="file" type="file" accept=".json,application/json" required/></Field><label className="checkbox-field"><input type="checkbox" required/>I have kept a recovery copy and understand this replaces the current workspace.</label>{error&&<p className="form-error" role="alert">{error}</p>}<button className="button primary full-width" disabled={busy}>{busy?'Working…':'Validate and restore corrected ledger'}</button></form>:<>
   {(modal==='import'||modal==='restore')?<form onSubmit={importFile}>{modal==='import'&&<><Field label="Import into account">{accountSelect}</Field><div className="csv-example"><strong>CSV format</strong><code>date,merchant,amount,category,note<br/>2026-11-15,Coffee,-4.50,Food & drink,Latte</code><span>ISO dates · dot decimals · negative amounts for expenses.<br/>Matching account, date, merchant, amount and note are skipped.</span></div></>}<Field label={modal==='restore'?'Encrypted backup (.geld)':'CSV file'}><input ref={fileRef} name="file" type="file" accept={modal==='restore'?'.geld,application/json':'.csv,text/csv'} required/></Field>{modal==='restore'&&<><Field label="Backup passphrase"><input name="password" type="password" required autoComplete="off"/></Field><label className="checkbox-field"><input type="checkbox" required/>I understand this replaces all current accounts, transactions, budgets and drafts.</label></>}{error&&<p className="form-error" role="alert">{error}</p>}<button className="button primary full-width" disabled={busy}>{busy?'Working…':modal==='restore'?'Unlock & restore':'Import transactions'}<ArrowRight size={16}/></button></form>:modal==='backup'?<form onSubmit={backup}><Field label="Passphrase (12+ characters)"><input name="password" type="password" minLength={12} required autoComplete="new-password"/></Field><Field label="Confirm passphrase"><input name="confirm" type="password" minLength={12} required autoComplete="new-password"/></Field><div className="notice"><LockKeyhole size={17}/><span>AES-256-GCM encryption. Your passphrase never leaves this device and cannot be recovered.</span></div>{error&&<p className="form-error" role="alert">{error}</p>}<button className="button primary full-width" disabled={busy}>{busy?'Encrypting…':'Download encrypted backup'}<Download size={16}/></button></form>:<form onSubmit={addRecord}>
    {modal==='account'&&<><Field label="Account name"><input name="name" placeholder="e.g. Everyday" required maxLength={60}/></Field><div className="form-grid"><Field label="Bank / provider"><input name="bank" placeholder="e.g. My bank" maxLength={60}/></Field><Field label="Account type"><select name="kind"><option>Current account</option><option>Savings</option><option>Cash</option></select></Field></div><Field label="Opening balance (€)"><input name="balance" inputMode="decimal" placeholder="0.00" required/></Field><Field label="IBAN (optional, display only)"><input name="iban" placeholder="DE…" maxLength={42}/></Field></>}
    {modal==='transaction'&&<><Field label="Merchant / sender"><input name="merchant" required placeholder="e.g. The corner café" maxLength={150}/></Field><div className="form-grid"><Field label="Amount (€)"><input name="amount" placeholder="-4.50" inputMode="decimal" required/></Field><Field label="Date"><input name="date" type="date" defaultValue={today()} required/></Field></div><Field label="Account">{accountSelect}</Field><Field label="Category"><select name="category">{categories.map(c=><option key={c}>{c}</option>)}</select></Field><Field label="Note (optional)"><input name="note" placeholder="A little context…" maxLength={300}/></Field><small className="muted">Use negative amounts for expenses, positive for income.</small></>}
    {modal==='payment'&&<><Field label="From account">{accountSelect}</Field><Field label="Recipient name"><input name="recipient" required placeholder="Full name or company" maxLength={150}/></Field><Field label="Recipient IBAN"><input name="iban" required placeholder="DE89 3704 0044 0532 0130 00" maxLength={42}/></Field><Field label="Amount (€)"><input name="amount" required inputMode="decimal" placeholder="0.00"/></Field><Field label="Reference"><input name="reference" maxLength={140} placeholder="What's it for?"/></Field></>}
    {modal==='budget'&&<><Field label="Category"><select name="category">{categories.filter(c=>c!=='Income'&&c!=='Transfers').map(c=><option key={c}>{c}</option>)}</select></Field><Field label="Monthly limit (€)"><input name="limit" inputMode="decimal" placeholder="300.00" required/></Field></>}
    {error&&<p className="form-error" role="alert">{error}</p>}<button className="button primary full-width" disabled={!ledger.accounts.length&&modal!=='account'&&modal!=='budget'}>{modal==='payment'?'Save payment draft':modal==='budget'?'Save monthly budget':modal==='account'?'Add account':'Save transaction'}<ArrowRight size={16}/></button></form>}</>}</>}
  </section></div>}
 </div>;
}
function Cashflow({ledger,month,count,hidden}:{ledger:Ledger;month:string;count:number;hidden:boolean}) {
 const [year,m]=month.split('-').map(Number);
 const data=Array.from({length:count},(_,i)=>{const date=new Date(year,m-count+i,1,12);const key=`${date.getFullYear()}-${String(date.getMonth()+1).padStart(2,'0')}`;const tx=ledger.transactions.filter(t=>t.date.startsWith(key)&&t.category!=='Transfers');return {name:date.toLocaleDateString('en',{month:'short'}),income:tx.filter(t=>t.amount>0).reduce((s,t)=>s+t.amount,0),expense:-tx.filter(t=>t.amount<0).reduce((s,t)=>s+t.amount,0)};});
 const max=Math.max(100000,...data.flatMap(d=>[d.income,d.expense])); const ceiling=Math.ceil(max/100000)*100000;
 return <div className="chart" role="img" aria-label={`Monthly income and spending for ${count} months ending ${month}. ${hidden?'Values hidden.':data.map(d=>`${d.name}: income ${money(d.income)}, spending ${money(d.expense)}`).join('; ')}`}><div className="chart-y">{[1,.75,.5,.25,0].map(v=><span key={v}>{hidden?'•••':v===0?'€0':`€${ceiling*v/100000}k`}</span>)}</div><div className="chart-plot"><div className="chart-grid">{[0,1,2,3,4].map(i=><i key={i}/>)}</div><div className="chart-columns">{data.map((d,i)=><div className={`chart-column ${i===count-1?'current':''}`} key={i}><div className="bar-pair"><div className="bar income-bar" style={{height:`${d.income/ceiling*100}%`}} title={hidden?'Income hidden':`Income: ${money(d.income)}`}/><div className="bar expense-bar" style={{height:`${d.expense/ceiling*100}%`}} title={hidden?'Spending hidden':`Spending: ${money(d.expense)}`}/></div><span>{d.name}</span></div>)}</div></div></div>;
}
