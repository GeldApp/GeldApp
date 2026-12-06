import { useEffect, useRef, useState, type FormEvent } from 'react';
import { Fingerprint, LockKeyhole, ShieldCheck } from 'lucide-react';
import { demoLedger } from './demo';
import { MAX_LEDGER_BYTES, validateLedger } from './domain';
import { errorMessage, getVaultSessionSnapshot, migrateLegacyVault, readUtf8File, recoverPreviousVault, setupVault, unlockBiometric, unlockVault, type VaultStatus } from './storage';
import { parseStrictJson } from './strict-json';
import { defaultDataProtectionGroupDeclared } from './biometric-status';
import { RecoveryExtractor } from './Recovery';
import './vault.css';

export function VaultGate({status,onUnlocked,isGenerationCurrent,reconcileStatus}:{status:VaultStatus;onUnlocked:(generation:number)=>Promise<void>;isGenerationCurrent:(generation:number)=>boolean;reconcileStatus:()=>Promise<void>}) {
 const [passphrase,setPassphrase]=useState(''); const [confirm,setConfirm]=useState(''); const [source,setSource]=useState(status.legacy_files[0]||'');
 const [error,setError]=useState(''); const [busy,setBusy]=useState(false); const [confirmRecovery,setConfirmRecovery]=useState(false);
 const [corrected,setCorrected]=useState(false);const [correctedFile,setCorrectedFile]=useState<File|null>(null);
 const attempt=useRef(0);
 const statusRef=useRef(status);statusRef.current=status;const lastGeneration=useRef(status.generation);
 useEffect(()=>{if(lastGeneration.current===status.generation)return;lastGeneration.current=status.generation;attempt.current+=1;setPassphrase('');setConfirm('');setError('');setBusy(false);setConfirmRecovery(false);setCorrected(false);setCorrectedFile(null);setSource(statusRef.current.legacy_files[0]||'');},[status.generation]);
 const lockNotice=status.lock_reason==='idle'
  ? 'The vault locked after five minutes without activity. If you were editing, your latest unsaved changes may be missing; review your recent changes after unlocking.'
  : ['sleep','screen-sleep','session-lock','session-switch','session-inactive'].includes(status.lock_reason||'')
   ? 'The vault locked when the device or session became inactive. If you were editing, your latest unsaved changes may be missing; review your recent changes after unlocking.'
   : null;
 async function submit(event:FormEvent) {
  event.preventDefault();const generation=status.generation;const operation=++attempt.current;const current=()=>operation===attempt.current&&isGenerationCurrent(generation);let secret=passphrase;let confirmation=confirm;setPassphrase('');setConfirm('');setError('');setBusy(true);
  try {
   if(status.vault_exists) await unlockVault(secret,generation);
   else if(status.legacy_files.length) {
    if(secret!==confirmation) throw new Error('Passphrases do not match.');
    if(corrected) {
     if(!correctedFile||!correctedFile.size)throw new Error('Choose a corrected JSON ledger.');
     if(correctedFile.size>MAX_LEDGER_BYTES)throw new Error('Ledger exceeds 30 MB.');
     const ledger=validateLedger(parseStrictJson(await readUtf8File(correctedFile)));
     if(!current())return;
     await setupVault(secret,ledger,generation);
    } else await migrateLegacyVault(secret,source,generation);
   } else {
    if(secret!==confirmation) throw new Error('Passphrases do not match.');
    await setupVault(secret,demoLedger(),generation);
   }
   secret='';confirmation='';if(!current())return;
   await onUnlocked(generation);
  } catch(e) {secret='';confirmation='';if(current()){await reconcileStatus().catch(()=>{});if(current())setError(errorMessage(e));}}
  finally {secret='';confirmation='';if(current())setBusy(false);}
 }
 async function biometric() {
  const generation=status.generation;const operation=++attempt.current;const current=()=>operation===attempt.current&&isGenerationCurrent(generation);setError('');setBusy(true);
  try { await unlockBiometric(generation);if(!current())return;await onUnlocked(generation); }
  catch(e) {if(current()){await reconcileStatus().catch(()=>{});if(current())setError(errorMessage(e));}}
  finally {if(current())setBusy(false);}
 }
 async function recover() {
  const generation=status.generation;const operation=++attempt.current;const current=()=>operation===attempt.current&&isGenerationCurrent(generation);let secret=passphrase;setPassphrase('');setError('');setBusy(true);
  try { await recoverPreviousVault(secret,generation);secret='';if(!current())return;setConfirmRecovery(false);await onUnlocked(generation); }
  catch(e) {secret='';if(current()){await reconcileStatus().catch(()=>{});if(current())setError(errorMessage(e));}}
  finally {secret='';if(current())setBusy(false);}
 }
 const initial=!status.vault_exists;
 return <main className="vault-screen"><section className="vault-card">
  <span className="settings-icon mint"><LockKeyhole/></span>
  <p className="eyebrow">GELDAPP · PRIVATE BY DESIGN</p>
  <h1>{initial?(status.legacy_files.length?'Protect your saved data.':'Create your private vault.'):'Welcome back.'}</h1>
  <p>{initial?(status.legacy_files.length?'Choose one existing ledger snapshot to encrypt. The original files stay in place until you review them.':'Your ledger will be encrypted on this device. Keep your passphrase safe; it is the recovery key.'):'Unlock your encrypted ledger with your passphrase.'}</p>
  {lockNotice&&<div className="notice" role="status"><LockKeyhole size={17}/><span>{lockNotice}</span></div>}
  {status.legacy_files.length>0&&!status.vault_exists&&<div className="vault-migration"><strong>Plaintext snapshots found</strong><label className="field"><span>Choose the version to migrate</span><select value={source} onChange={e=>setSource(e.target.value)}>{status.legacy_files.map(name=><option key={name}>{name}</option>)}</select></label><small>The originals remain unencrypted in {status.legacy_directory}. If a snapshot exceeds current limits, copy it from this folder, keep the original safe, and edit a separate JSON copy. Never remove records without keeping your recovery copy.</small></div>}
  <form data-vault-setup onSubmit={submit}>
   {initial&&status.legacy_files.length>0&&<><label className="checkbox-field"><input type="checkbox" checked={corrected} onChange={e=>setCorrected(e.target.checked)}/>Use a corrected JSON copy instead of the selected snapshot</label>{corrected&&<label className="field"><span>Corrected JSON ledger</span><input type="file" accept=".json,application/json" required onChange={e=>setCorrectedFile(e.target.files?.[0]||null)}/></label>}</>}
   <label className="field"><span>Passphrase</span><input type="password" autoComplete={initial?'new-password':'current-password'} minLength={initial?12:1} required value={passphrase} onChange={e=>setPassphrase(e.target.value)}/></label>
   {initial&&<label className="field"><span>Confirm passphrase</span><input type="password" autoComplete="new-password" minLength={12} required value={confirm} onChange={e=>setConfirm(e.target.value)}/></label>}
   {error&&<p className="form-error" role="alert">{error}</p>}
   <button className="button primary full-width" disabled={busy}>{busy?'Securing…':initial?(status.legacy_files.length?'Encrypt selected snapshot':'Create encrypted vault'):'Unlock vault'} <ShieldCheck size={17}/></button>
  </form>
  {!initial&&status.biometric_enabled&&status.biometric_available&&<button className="button secondary full-width vault-biometric" disabled={busy} onClick={biometric}><Fingerprint size={18}/> Unlock with Touch ID</button>}
  {!initial&&status.biometric_enabled&&!status.biometric_available&&<p className="muted">{defaultDataProtectionGroupDeclared(status.biometric_signing_entitlements)===false?'This signed build does not expose a default Data Protection Keychain access group. Use your passphrase.':'Biometric unlocking is unavailable right now. Use your passphrase.'}</p>}
  {!initial&&status.previous_vault_exists&&<div className="vault-recovery"><strong>Previous encrypted snapshot available</strong><small>Recovery rolls back to the last encrypted save. The current file is preserved separately, and the previous copy remains unchanged.</small><label className="checkbox-field"><input type="checkbox" checked={confirmRecovery} onChange={e=>setConfirmRecovery(e.target.checked)}/>I understand this restores the prior snapshot.</label><button type="button" className="button secondary full-width" disabled={busy||!confirmRecovery||!passphrase} onClick={recover}>Recover previous snapshot</button></div>}
  <RecoveryExtractor key={status.generation} isCurrent={()=>isGenerationCurrent(status.generation)} authorize={async()=>{const snapshot=await getVaultSessionSnapshot();return snapshot.generation===status.generation&&snapshot.session_active&&!snapshot.unlocked;}}/>
  {initial&&status.legacy_files.length===0&&<small className="muted">A small sample ledger is added so you can explore the app. Replace it with your own data when ready.</small>}
 </section></main>;
}
