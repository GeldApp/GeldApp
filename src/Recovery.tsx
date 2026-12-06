import { useState, type FormEvent } from 'react';
import { MAX_BACKUP_BYTES, MAX_LEDGER_BYTES, utf8ByteLength, validateLedger, type Ledger } from './domain';
import { decryptRecoveryBackup, download, encryptRecoveryBackup, errorMessage, exportRecoveryJson, readUtf8File, restoreBrowserLedger, saveLedger, vaultActivity } from './storage';
import { parseStrictJson } from './strict-json';

async function restoreCorrectedLedger(form:HTMLFormElement,generation:number=0,isCurrent:()=>boolean=()=>true,browserSnapshot?:string) {
 const file=new FormData(form).get('file');
 if(!(file instanceof File)||!file.size)throw new Error('Choose a corrected JSON file.');
 if(file.size>MAX_LEDGER_BYTES)throw new Error('Ledger exceeds 30 MB.');
 const text=await readUtf8File(file);
 if(utf8ByteLength(text)>MAX_LEDGER_BYTES)throw new Error('Ledger exceeds 30 MB.');
 const ledger=validateLedger(parseStrictJson(text));
 if(!isCurrent())throw new Error('The vault session ended.');
 if(browserSnapshot!==undefined)restoreBrowserLedger(ledger,browserSnapshot);else await saveLedger(ledger,generation);
 return ledger;
}

export function BrowserRecovery({raw,onRestored}:{raw:string;onRestored:(ledger:Ledger)=>void}) {
 const [error,setError]=useState('');const [busy,setBusy]=useState(false);
 async function restore(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();setError('');setBusy(true);
  try {const ledger=await restoreCorrectedLedger(event.currentTarget,0,()=>true,raw);onRestored(ledger);}
  catch(e) {setError(`Could not restore the corrected ledger: ${errorMessage(e)}`);} finally {setBusy(false);}
 }
 return <main className="vault-screen"><section className="vault-card">
  <h1>Your browser data needs recovery.</h1>
  <p>The saved browser ledger cannot be opened under the current limits or validation rules. It has been left untouched, and normal editing is disabled to prevent data loss.</p>
  <p>Download the original data before making any changes. This JSON is unencrypted and may contain financial data; store and delete it securely. Browser preview storage is also unencrypted.</p>
  <button type="button" className="button secondary full-width" disabled={busy} onClick={()=>download('GeldApp-recovery.json',raw)}>Download unencrypted JSON</button>
  <p>Make a separate corrected JSON copy within the current limits, then select it below. Keep the original recovery copy safe: restoring replaces the saved browser ledger.</p>
  <RecoveryExtractor/>
  <form onSubmit={restore}><label className="field"><span>Corrected JSON ledger</span><input name="file" type="file" accept=".json,application/json" required/></label><label className="checkbox-field"><input type="checkbox" required/>I have kept a recovery copy and understand this replaces the current workspace.</label><button className="button secondary full-width" disabled={busy}>Validate and restore corrected ledger</button></form>
  {error&&<p className="form-error" role="alert">{error}</p>}
 </section></main>;
}

export function Recovery({raw,generation,isCurrent,onRestored,onLock}:{raw:string;generation:number;isCurrent:()=>boolean;onRestored:(ledger:Ledger)=>void;onLock:()=>Promise<void>}) {
 const [error,setError]=useState(''); const [message,setMessage]=useState(''); const [busy,setBusy]=useState(false);
 async function authorize() {if(!isCurrent())throw new Error('The vault session ended.');await vaultActivity(generation);if(!isCurrent())throw new Error('The vault session ended.');}
 async function plaintext(data=raw) {if(!isCurrent())throw new Error('The vault session ended.');return exportRecoveryJson(data,generation);}
 async function downloadPlaintext() {setError('');setBusy(true);try {const path=await plaintext();if(isCurrent())setMessage(`Unencrypted recovery JSON saved to ${path}. Store and delete it securely.`);} catch(e) {if(isCurrent())setError(errorMessage(e));} finally {if(isCurrent())setBusy(false);}}
 async function backup(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();setError('');setBusy(true);
  try { const f=new FormData(event.currentTarget); const password=String(f.get('password')); if(password!==f.get('confirm')) throw new Error('Passphrases do not match.'); const encrypted=await encryptRecoveryBackup(raw,password);await authorize();if(!isCurrent())return;download('GeldApp-recovery.geld',encrypted);setMessage('Encrypted recovery backup downloaded. Keep it and its passphrase safe.'); }
  catch(e) { if(isCurrent())setError(errorMessage(e)); } finally { if(isCurrent())setBusy(false); }
 }
 async function restore(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();setError('');setBusy(true);
  try { const ledger=await restoreCorrectedLedger(event.currentTarget,generation,isCurrent);if(isCurrent())onRestored(ledger); }
  catch(e) { if(isCurrent())setError(`Could not restore the corrected ledger: ${errorMessage(e)}`); } finally { if(isCurrent())setBusy(false); }
 }
 async function lock() { setError('');setBusy(true);try { await onLock(); } catch(e) {setError(errorMessage(e));setBusy(false);} }
 return <main className="vault-screen"><section className="vault-card">
  <h1>Your vault needs recovery.</h1>
  <p>Your authenticated vault contains data that exceeds current limits. It has not been changed. Normal editing is disabled to prevent data loss.</p>
  <p>Download an encrypted recovery copy first. It preserves all records, but cannot be restored until its contents meet current limits. Keep the original vault and your recovery copy safe.</p>
  <form onSubmit={backup}><label className="field"><span>Recovery copy passphrase</span><input name="password" type="password" minLength={12} required autoComplete="new-password"/></label><label className="field"><span>Confirm passphrase</span><input name="confirm" type="password" minLength={12} required autoComplete="new-password"/></label><button className="button primary full-width" disabled={busy}>Download encrypted recovery copy</button></form>
  <p>To migrate, export the complete JSON, make a separate corrected copy within the current limits, then select that copy below. JSON is unencrypted and contains all your financial data; store and delete it securely. Never remove records without keeping your recovery copy.</p>
  <p>Current limits: 100 accounts, 10,000 transactions, 1,000 budgets and 1,000 drafts; text fields up to 4,096 UTF-8 bytes, IDs up to 128 bytes, IBANs and account colors up to 64 bytes, and the complete ledger up to 30 MB. All transaction and draft account references must still point to existing accounts.</p>
  <button className="button secondary full-width" disabled={busy} onClick={downloadPlaintext}>Download unencrypted JSON</button>
  <form onSubmit={restore}><label className="field"><span>Corrected JSON ledger</span><input name="file" type="file" accept=".json,application/json" required/></label><label className="checkbox-field"><input type="checkbox" required/>I have kept a recovery copy and understand this replaces the current workspace.</label><button className="button secondary full-width" disabled={busy}>Validate and restore corrected ledger</button></form>
  <RecoveryExtractor isCurrent={isCurrent} exportPlaintext={plaintext}/>
  {error&&<p className="form-error" role="alert">{error}</p>}{message&&<p role="status">{message}</p>}
  <button className="button secondary full-width" disabled={busy} onClick={lock}>Lock without changes</button>
 </section></main>;
}

export function RecoveryExtractor({isCurrent=()=>true,exportPlaintext}:{isCurrent?:()=>boolean;exportPlaintext?:(data:string)=>Promise<string>}) {
 const [error,setError]=useState('');const [message,setMessage]=useState('');const [busy,setBusy]=useState(false);
 async function extract(event:FormEvent<HTMLFormElement>) {
  event.preventDefault();setError('');setBusy(true);
  try {const f=new FormData(event.currentTarget);const file=f.get('backup');if(!(file instanceof File)||!file.size)throw new Error('Choose an encrypted recovery copy.');if(file.size>MAX_BACKUP_BYTES)throw new Error('Encrypted backup exceeds 42 MB.');const data=await decryptRecoveryBackup(await readUtf8File(file),String(f.get('password')));if(!isCurrent())return;if(exportPlaintext){const path=await exportPlaintext(data);if(!isCurrent())return;setMessage(`Unencrypted recovery JSON saved to ${path}. Store and delete it securely.`);}else{download('GeldApp-recovery.json',data);setMessage('Unencrypted recovery JSON downloaded. Store and delete it securely.');}}
  catch(e) {if(isCurrent())setError(errorMessage(e));} finally {if(isCurrent())setBusy(false);}
 }
 return <details><summary>Extract an encrypted recovery copy</summary><p>This downloads unencrypted financial data. Store and delete the JSON securely.</p><form onSubmit={extract}><label className="field"><span>Encrypted recovery copy</span><input name="backup" type="file" accept=".geld,application/json" required/></label><label className="field"><span>Recovery copy passphrase</span><input name="password" type="password" required autoComplete="off"/></label><button className="button secondary full-width" disabled={busy}>Decrypt and download JSON</button></form>{error&&<p className="form-error" role="alert">{error}</p>}{message&&<p role="status">{message}</p>}</details>;
}
