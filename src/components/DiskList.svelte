<script lang="ts">
	import { disks } from '#lib/stores/disks';
	import { status } from '#lib/stores/status';
	import DiskCard from './DiskCard.svelte';
	import PassphraseDialog from './PassphraseDialog.svelte';
	import { onMount } from 'svelte';
	import { listen } from '@tauri-apps/api/event';
	import { startDiskWatcher, ejectDisk } from '#lib/api';
	import { Events } from '#lib/constants';
	import { logAction, logError } from '#lib/logger';

	let ejectingDevice: string | null = $state(null);
	let showErrorDetails = $state(false);

	function summarizeError(error: string): { summary: string; details: string | null } {
		// Look for the most relevant error line
		const lines = error.split('\n').map((l) => l.trim()).filter(Boolean);

		// Try to find a Linux mount error line (most useful to the user)
		const mountError = lines.find((l) => l.startsWith('Linux: mount:'));
		if (mountError) {
			// Strip the "Linux: " prefix for cleaner display
			const summary = 'Mount failed: ' + mountError.replace(/^Linux:\s*/, '');
			return { summary, details: lines.length > 1 ? error : null };
		}

		// Try to find any "Mount failed:" prefix
		const mountFailed = lines.find((l) => l.startsWith('Mount failed:'));
		if (mountFailed) {
			return { summary: mountFailed, details: lines.length > 1 ? error : null };
		}

		// Fallback: first meaningful line as summary
		const summary = lines[0] || error;
		return { summary, details: lines.length > 1 ? error : null };
	}

	let passphraseDevice: string | null = $state(null);
	let passphraseReadOnly = $state(false);
	let passphraseExtraOptions = $state('');
	let passphraseIgnorePermissions = $state(false);
	let passphraseError: string | null = $state(null);
	let submittingPassphrase = $state(false);

	onMount(() => {
		disks.refresh();

		// Start watching for disk changes
		startDiskWatcher().catch((e) => logError('startDiskWatcher', e));

		// Listen for disk change events and auto-refresh (silent mode to avoid auth dialogs)
		const unlisten = listen(Events.DISKS_CHANGED, () => {
			disks.refresh(undefined, true);
		});

		return () => {
			unlisten.then((fn) => fn());
			disks.cleanup();
		};
	});

	function handleRequestPassphrase(device: string, readOnly: boolean, extraOptions: string, ignorePermissions: boolean) {
		passphraseDevice = device;
		passphraseReadOnly = readOnly;
		passphraseExtraOptions = extraOptions;
		passphraseIgnorePermissions = ignorePermissions;
		passphraseError = null;
	}

	async function handlePassphraseSubmit(passphrase?: string, keyFile?: string) {
		if (submittingPassphrase || !passphraseDevice) return;
		submittingPassphrase = true;
		try {
			const device = passphraseDevice;
			const ro = passphraseReadOnly;
			const extra = passphraseExtraOptions;
			const ignorePerms = passphraseIgnorePermissions;
			const result = await disks.mount(device, passphrase, ro, extra, ignorePerms, keyFile);
			if (result === 'success') {
				passphraseDevice = null;
				passphraseError = null;
				status.refresh();
			} else if (result === 'encryption_required') {
				// Wrong passphrase — keep dialog open with error
				passphraseError = 'Incorrect passphrase or recovery key. Please try again.';
			} else if (result === 'error') {
				passphraseError = $disks.error || 'Unable to unlock the volume. Please try again.';
			} else {
				passphraseDevice = null;
				passphraseError = null;
			}
		} finally {
			submittingPassphrase = false;
		}
	}

	function handlePassphraseCancel() {
		passphraseDevice = null;
		passphraseError = null;
	}

	function handleRefresh() {
		disks.refresh();
	}

	function handleAdminModeToggle(e: Event) {
		const checked = (e.target as HTMLInputElement).checked;
		disks.setAdminMode(checked);
		disks.refresh(checked);
	}

	async function handleEject(device: string) {
		if (ejectingDevice) return; // Already ejecting something
		ejectingDevice = device;
		try {
			logAction('Ejecting disk', { device });
			await ejectDisk(device);
			logAction('Disk ejected', { device });
			// Refresh after successful eject
			disks.refresh();
		} catch (e) {
			logError('eject', e);
		} finally {
			ejectingDevice = null;
		}
	}
</script>

<div class="disk-list">
	<div class="header">
		<h2>Available Disks</h2>
		<div class="header-controls">
			<label class="admin-toggle" title="Show more details (requires admin password)">
				<input
					type="checkbox"
					checked={$disks.adminMode}
					onchange={handleAdminModeToggle}
					disabled={$disks.loading}
				/>
				<span>Admin mode</span>
			</label>
			<button class="refresh-btn" onclick={handleRefresh} disabled={$disks.loading}>
				{#if $disks.loading}
					<span class="spinner"></span>
				{:else}
					Refresh
				{/if}
			</button>
		</div>
	</div>

	{#if $disks.error}
		{const { summary, details } = $derived(summarizeError($disks.error))}
		<div class="error-banner" role="alert">
			<span class="error-icon">!</span>
			<div class="error-content">
				<div class="error-top">
					<span class="error-message">{summary}</span>
					<div class="error-actions">
						{#if details}
							<button class="details-btn" aria-expanded={showErrorDetails} onclick={() => (showErrorDetails = !showErrorDetails)}>
								{showErrorDetails ? 'Less' : 'Details'}
							</button>
						{/if}
						<button class="dismiss-btn" onclick={() => { disks.clearError(); showErrorDetails = false; }}>Dismiss</button>
					</div>
				</div>
				{#if showErrorDetails && details}
					<pre class="error-details">{details}</pre>
				{/if}
			</div>
		</div>
	{/if}

	{#if !$disks.loading && !$disks.adminMode && $disks.disks.length > 0}
		<div class="admin-hint">
			<span class="hint-icon">i</span>
			<span class="hint-text">
				{#if !$disks.hasSupportedPartitions}
					No supported filesystems detected. Enable <strong>Admin mode</strong> for reliable filesystem detection.
				{:else}
					Enable <strong>Admin mode</strong> to reliably detect filesystems, RAID arrays, LVM volumes, and encrypted partitions.
				{/if}
			</span>
		</div>
	{/if}

	{#if $disks.loading && $disks.disks.length === 0}
		<div class="loading" role="status" aria-busy="true">
			<span class="spinner large" aria-hidden="true"></span>
			<span>Scanning disks...</span>
		</div>
	{:else if $disks.disks.length === 0}
		<div class="empty">
			<p>No external disks found.</p>
			<p class="hint">Connect a drive to get started.</p>
		</div>
	{:else}
		{#each $disks.disks as disk (disk.device)}
			<div class="disk-group">
				<div class="disk-header">
					{#if disk.disk_type === 'raid'}
						<span class="disk-label">Autodetected <span class="type-badge raid">RAID</span> volume</span>
					{:else if disk.disk_type === 'lvm'}
						<span class="disk-label">Autodetected <span class="type-badge lvm">LVM</span> volume group</span>
					{:else}
						<span class="disk-device">{disk.device}</span>
						{#if disk.model}
							<span class="disk-model">{disk.model}</span>
						{/if}
					{/if}
					<span class="disk-size">{disk.size}</span>
					{#if disk.is_external}
						<button
							class="eject-btn"
							onclick={() => handleEject(disk.device)}
							disabled={ejectingDevice === disk.device}
							title="Eject disk (safely remove)"
						>
							{#if ejectingDevice === disk.device}
								<span class="spinner small"></span>
							{:else}
								⏏
							{/if}
						</button>
					{/if}
				</div>
				<div class="partitions">
					{#each disk.partitions as partition (partition.device)}
						<DiskCard {partition} onRequestPassphrase={handleRequestPassphrase} />
					{/each}
				</div>
			</div>
		{/each}
	{/if}
</div>

{#if passphraseDevice}
	<PassphraseDialog
		device={passphraseDevice}
		errorMessage={passphraseError}
		submitting={submittingPassphrase}
		onSubmit={handlePassphraseSubmit}
		onCancel={handlePassphraseCancel}
	/>
{/if}

<style>
	.disk-list {
		flex: 1;
		overflow-y: auto;
	}

	.header {
		display: flex;
		align-items: center;
		justify-content: space-between;
		margin-bottom: 16px;
	}

	.header h2 {
		font-size: 18px;
		font-weight: 600;
		color: var(--text-primary);
		margin: 0;
	}

	.header-controls {
		display: flex;
		align-items: center;
		gap: 12px;
	}

	.admin-toggle {
		display: flex;
		align-items: center;
		gap: 6px;
		font-size: 13px;
		color: var(--text-secondary);
		cursor: pointer;
	}

	.admin-toggle input {
		cursor: pointer;
	}

	.admin-toggle input:disabled {
		cursor: not-allowed;
	}

	.refresh-btn {
		display: flex;
		align-items: center;
		gap: 6px;
		padding: 6px 12px;
		border-radius: 6px;
		border: 1px solid var(--border-color);
		background: var(--button-secondary-bg);
		color: var(--text-primary);
		font-size: 13px;
		cursor: pointer;
		transition: background-color 0.15s;
	}

	.refresh-btn:hover:not(:disabled) {
		background: var(--button-secondary-hover);
	}

	.refresh-btn:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	.error-banner {
		display: flex;
		align-items: flex-start;
		gap: 10px;
		padding: 12px 16px;
		background: var(--error-bg);
		border: 1px solid var(--error-border);
		border-radius: 8px;
		margin-bottom: 16px;
	}

	.error-icon {
		width: 20px;
		height: 20px;
		display: flex;
		align-items: center;
		justify-content: center;
		background: var(--error-color);
		color: white;
		border-radius: 50%;
		font-size: 12px;
		font-weight: bold;
		flex-shrink: 0;
		margin-top: 1px;
	}

	.error-content {
		flex: 1;
		min-width: 0;
	}

	.error-top {
		display: flex;
		align-items: center;
		gap: 10px;
	}

	.error-message {
		flex: 1;
		font-size: 13px;
		color: var(--error-color);
	}

	.error-actions {
		display: flex;
		gap: 6px;
		flex-shrink: 0;
	}

	.details-btn {
		padding: 4px 10px;
		border-radius: 4px;
		border: 1px solid var(--error-border);
		background: transparent;
		color: var(--error-color);
		font-size: 12px;
		cursor: pointer;
	}

	.details-btn:hover {
		background: var(--error-border);
	}

	.dismiss-btn {
		padding: 4px 10px;
		border-radius: 4px;
		border: none;
		background: var(--error-color);
		color: white;
		font-size: 12px;
		cursor: pointer;
	}

	.error-details {
		margin: 10px 0 0;
		padding: 10px;
		background: var(--card-bg);
		border: 1px solid var(--border-color);
		border-radius: 6px;
		font-size: 11px;
		font-family: monospace;
		color: var(--text-secondary);
		white-space: pre-wrap;
		word-break: break-word;
		max-height: 200px;
		overflow-y: auto;
	}

	.admin-hint {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 12px 16px;
		background: var(--info-bg);
		border: 1px solid var(--info-border);
		border-radius: 8px;
		margin-bottom: 16px;
	}

	.hint-icon {
		width: 20px;
		height: 20px;
		display: flex;
		align-items: center;
		justify-content: center;
		background: var(--info-color);
		color: white;
		border-radius: 50%;
		font-size: 12px;
		font-weight: bold;
		font-style: italic;
	}

	.hint-text {
		flex: 1;
		font-size: 13px;
		color: var(--info-text);
	}

	.hint-text strong {
		color: var(--info-text-dark);
	}

	.loading,
	.empty {
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		padding: 48px;
		color: var(--text-secondary);
	}

	.loading {
		gap: 12px;
	}

	.empty p {
		margin: 4px 0;
	}

	.empty .hint {
		font-size: 13px;
		color: var(--text-tertiary);
	}

	.disk-group {
		margin-bottom: 20px;
	}

	.disk-header {
		display: flex;
		align-items: center;
		gap: 10px;
		margin-bottom: 8px;
		padding: 0 4px;
	}

	.disk-device {
		font-family: monospace;
		font-weight: 600;
		color: var(--text-primary);
	}

	.disk-label {
		font-size: 14px;
		font-weight: 500;
		color: var(--text-primary);
	}

	.type-badge {
		font-size: 11px;
		font-weight: 600;
		padding: 1px 6px;
		border-radius: 4px;
	}

	.type-badge.raid {
		background: var(--info-bg);
		color: var(--info-color);
	}

	.type-badge.lvm {
		background: var(--lvm-bg);
		color: var(--lvm-color);
	}

	.disk-model {
		font-size: 13px;
		color: var(--text-secondary);
	}

	.disk-size {
		font-size: 12px;
		color: var(--text-tertiary);
		margin-left: auto;
	}

	.eject-btn {
		padding: 4px 8px;
		border-radius: 4px;
		border: 1px solid var(--border-color);
		background: var(--button-secondary-bg);
		color: var(--text-secondary);
		font-size: 14px;
		cursor: pointer;
		transition: all 0.15s;
		display: flex;
		align-items: center;
		justify-content: center;
		min-width: 32px;
	}

	.eject-btn:hover:not(:disabled) {
		background: var(--button-secondary-hover);
		color: var(--text-primary);
	}

	.eject-btn:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	.spinner.small {
		width: 12px;
		height: 12px;
		border-width: 2px;
	}

	.partitions {
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.spinner {
		width: 14px;
		height: 14px;
		border: 2px solid var(--border-color);
		border-top-color: var(--accent-color);
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}

	.spinner.large {
		width: 24px;
		height: 24px;
		border-width: 3px;
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
