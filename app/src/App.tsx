import { AppShell, Button, Progress, Space, Tabs, Text, useComputedColorScheme, useMantineColorScheme } from '@mantine/core';
import { useElementSize, useHotkeys, useInterval, useMediaQuery } from '@mantine/hooks';
import { notifications } from '@mantine/notifications';
import { invoke, isTauri } from '@tauri-apps/api/core';
import * as tauriEvent from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { onOpenUrl } from '@tauri-apps/plugin-deep-link';
import * as tauriLogger from '@tauri-apps/plugin-log';
import { relaunch } from '@tauri-apps/plugin-process';
import * as tauriUpdater from '@tauri-apps/plugin-updater';
import { useEffect, useRef, useState } from 'react';
import { ErrorBoundary } from 'react-error-boundary';
import { useTranslation } from 'react-i18next';
import { ImCross } from 'react-icons/im';
import classes from './App.module.css';
import MusicCasterAPI, { PlayerState } from './common/commands';
import { MusicCasterAPIContext, PlayerStateContext } from './common/contexts';
import { SEEK_STEP, clampVolume, seekTarget, stepVolume, volumeFromDigit } from './common/shortcuts';
import { fmtError, useLocalForage } from './common/utils';
import PlaybackAside from './components/PlaybackAside';
import { useTauriContext } from './tauri/TauriProvider';
import { TitleBar } from './tauri/TitleBar';
import FallbackAppRender from './views/FallbackErrorBoundary';
import MusicLibrary from './views/MusicLibrary';
import Queue from './views/Queue';

export default function () {
	const { t } = useTranslation();
	// check if using custom titlebar to adjust other components
	const { usingCustomTitleBar } = useTauriContext();
	const { toggleColorScheme } = useMantineColorScheme();
	const colorScheme = useComputedColorScheme();

	const [activeTab, setActiveTab] = useState<string | null>('queue');
	const [librarySearch, setLibrarySearch] = useState('');
	const searchArtistInLibrary = (artist: string) => {
		setLibrarySearch(`artist:${artist}`);
		setActiveTab('library');
	};
	// on narrow windows the playback aside is hidden and its content moves into a tab instead.
	// this media query, not AppShell's breakpoint, is the single source of truth so the CSS
	// collapse and the tab's existence can never disagree
	const asideHidden = useMediaQuery('(width < 680px)', false, { getInitialValueInEffect: false });
	// measured because the tab list can wrap to multiple lines on narrow windows; the tab
	// panels subtract the real height (via --tabs-list-height) instead of assuming one line
	const { ref: tabsListRef, height: tabsListHeight } = useElementSize();
	useEffect(() => {
		// the playing tab disappears when the aside comes back, so don't stay on it
		if (!asideHidden && activeTab === 'playing') setActiveTab('queue');
	}, [asideHidden]);
	// a one-shot command for PlaybackAside (open a modal, etc.), set by the tray menu or a shortcut
	const [uiAction, setUiAction] = useState<string | null>(null);
	// TODO: the player state should not be updated so often
	// Rather, keep track of each state independently, and try best to reduce re-renders
	// e.g. the queue is usually the same, therefore, we need a way to "diff" states.
	const [playerState, setPlayerState] = useState<PlayerState | null>(null);
	const [update, setUpdate] = useState<tauriUpdater.Update | null>(null);
	// Keep device discovery callbacks stable across playback position updates.
	const [api] = useState(() => new MusicCasterAPI());

	// shortcuts act on the state the UI is already showing, so no extra polling is needed
	const [preMuteVolume, setPreMuteVolume] = useLocalForage('preMuteVolume', 20);

	const runAction = async (action: () => Promise<unknown>, description: string) => {
		try {
			await action();
		} catch (error) {
			tauriLogger.error(`Shortcut "${description}" failed: ${fmtError(error)}`);
		}
	};

	// the player state poll lags behind held keys, so remember the last requested value until
	// the daemon reports a new one; otherwise every repeat would aim at the same target
	const pendingVolume = useRef<number | null>(null);
	const pendingSeek = useRef<number | null>(null);
	useEffect(() => { pendingVolume.current = null; }, [playerState?.volume]);
	useEffect(() => { pendingSeek.current = null; }, [playerState?.track_position]);

	const currentVolume = () => pendingVolume.current ?? clampVolume(playerState?.volume ?? 0);
	const changeVolume = (volume: number) => {
		pendingVolume.current = clampVolume(volume);
		return runAction(() => api.setVolume(clampVolume(volume)), 'change volume');
	};
	const skipTrack = (direction: 'next' | 'prev') => runAction(() => api[direction](), `${direction} track`);
	const seekBy = (delta: number) => {
		const position = pendingSeek.current ?? playerState?.track_position ?? 0;
		const target = seekTarget(position, delta, playerState?.track_length ?? 0);
		pendingSeek.current = target;
		return runAction(() => api.seek(target), 'seek');
	};
	const togglePlayPause = () => runAction(
		() => playerState?.status === 'PLAYING' ? api.pause() : api.play(),
		'play/pause'
	);
	// mute is a volume of zero; the volume to come back to is remembered across launches
	const toggleMute = () => {
		const volume = currentVolume();
		if (volume > 0) {
			setPreMuteVolume(volume);
			return changeVolume(0);
		}
		return changeVolume(preMuteVolume > 0 ? preMuteVolume : 20);
	};
	// the modals live in PlaybackAside, which only exists inside the playing tab on narrow windows
	const openPlaybackModal = (action: string) => {
		if (asideHidden) setActiveTab('playing');
		setUiAction(action);
	};

	/** ignore auto-repeat so holding a shortcut cannot skip a dozen tracks or spam the daemon */
	const once = (action: () => void) => (event: KeyboardEvent) => {
		if (!event.repeat) action();
	};

	// in-window shortcuts; see the README table. useHotkeys ignores input, textarea, and select
	// elements, so typing these letters in a search box or the metadata editor stays inert.
	// volume steps keep auto-repeat because holding the key should ramp the volume
	useHotkeys([
		['mod+J', toggleColorScheme],
		['k', once(togglePlayPause)],
		['shift+n', once(() => skipTrack('next'))],
		['shift+p', once(() => skipTrack('prev'))],
		['shift+b', once(() => skipTrack('prev'))],
		['j', once(() => seekBy(-SEEK_STEP))],
		['l', once(() => seekBy(SEEK_STEP))],
		['ctrl+r', once(() => runAction(() => api.toggleRepeat(), 'cycle repeat'))],
		['ctrl+m', once(toggleMute)],
		['ctrl+shift+q', once(() => runAction(() => api.exitApp(), 'exit program'))],
		['arrowup', () => changeVolume(stepVolume(currentVolume(), 1))],
		['arrowdown', () => changeVolume(stepVolume(currentVolume(), -1))],
		['a', () => changeVolume(stepVolume(currentVolume(), -1))],
		['d', () => changeVolume(stepVolume(currentVolume(), 1))],
		...Array.from('0123456789', (digit, value): [string, (event: KeyboardEvent) => void] => [digit, once(() => changeVolume(volumeFromDigit(value)))]),
		['ctrl+1', once(() => setActiveTab('queue'))],
		['ctrl+2', once(() => openPlaybackModal('url-play'))],
		['ctrl+3', once(() => setActiveTab('library'))],
		['ctrl+5', once(() => openPlaybackModal('timer-set'))],
		['ctrl+7', once(() => openPlaybackModal('settings'))],
	]);

	const installUpdate = async (update: tauriUpdater.Update) => {
		let contentLength = 0;
		let downloaded = 0;
		let lastLoggedPercent = 0;
		tauriLogger.info(`Updater: downloading v${update.version} (current: ${update.currentVersion})`);
		try {
			await update.download(event => {
				switch (event.event) {
					case 'Started':
						contentLength = event.data.contentLength ?? 0;
						tauriLogger.info(`Updater: download started, contentLength=${contentLength}`);
						notifications.show({
							id: 'UPDATE_NOTIF',
							title: t('installingUpdate', { v: update.version }),
							message: <>
								<Text size='sm' mb={4}>{t('relaunchMsg')}</Text>
								<Progress value={0} animated />
							</>,
							autoClose: false
						});
						break;
					case 'Progress': {
						downloaded += event.data.chunkLength;
						// if contentLength is unknown, show an animated full bar as an indeterminate indicator
						const percent = contentLength > 0 ? (downloaded / contentLength) * 100 : 100;
						if (percent - lastLoggedPercent >= 25) {
							lastLoggedPercent = percent;
							tauriLogger.info(`Updater: downloaded ${downloaded}/${contentLength} bytes (${percent.toFixed(0)}%)`);
						}
						notifications.update({
							id: 'UPDATE_NOTIF',
							title: t('installingUpdate', { v: update.version }),
							message: <>
								<Text size='sm' mb={4}>{t('relaunchMsg')}</Text>
								<Progress value={percent} animated />
							</>,
							autoClose: false
						});
						break;
					}
					case 'Finished':
						tauriLogger.info(`Updater: download finished (${downloaded} bytes), verifying signature`);
						notifications.update({
							id: 'UPDATE_NOTIF',
							title: t('installingUpdate', { v: update.version }),
							message: <>
								<Progress value={100} />
								<Text size='sm' mt={4}>{t('installingAndRelaunching')}</Text>
							</>,
							autoClose: false
						});
						break;
				}
			});
			try {
				await invoke('api_prepare_update_playback', { version: update.version });
			} catch (error) {
				tauriLogger.warn(`Updater: could not capture playback: ${fmtError(error)}`);
			}
			await update.install();
			tauriLogger.info('Updater: install complete, relaunching');
			await relaunch();
		} catch (error) {
			await invoke('api_clear_update_playback').catch(error => {
				tauriLogger.warn(`Updater: could not clear playback snapshot: ${fmtError(error)}`);
			});
			tauriLogger.error(`Updater: failed to install v${update.version}: ${fmtError(error)}`);
			notifications.update({
				id: 'UPDATE_NOTIF',
				title: t('updateFailed', { v: update.version }),
				color: 'red',
				message: <Text size='sm'>{fmtError(error)}</Text>,
				autoClose: false
			});
		}
	};

	const [scroller, setScroller] = useState<HTMLElement | null>(null);
	// load preferences using localForage
	const [announcementsRead, setAnnouncementsRead, announcementsReadLoading] = useLocalForage('announcementsRead', 0);

	const [navbarClearance, setNavbarClearance] = useState(0);
	const footerRef = useRef<HTMLElement | null>(null);
	useEffect(() => {
		if (footerRef.current) setNavbarClearance(footerRef.current.clientHeight);
	}, [announcementsRead]);


	// Tauri event listeners (run on mount)
	if (isTauri()) {
		const onOpenUrlRef = useRef({});

		useEffect(() => {
			const token = onOpenUrlRef.current;

			onOpenUrl((urls: string[]) => {
				if (token !== onOpenUrlRef.current) return;
				if (!urls[0]) return;

				try {
					const url = new URL(urls[0]);
					const params = url.searchParams;

					const queue = params.get('queue');
					const playnext = params.get('playnext');
					const uris = params.getAll('uri');

					tauriLogger.info(`onOpenUrl - queue: ${queue}, playnext: ${playnext}, uris: ${uris.join(', ')}`);

					if (uris.length > 0) {
						api.invokePlayUris({
							uris,
							queue: queue === 'true',
							play_next: playnext === 'true'
						});
					}
				} catch (error) {
					tauriLogger.error(`Failed to parse URL: ${fmtError(error)}`);
				}
			});

			return () => {
				onOpenUrlRef.current = {};
			};
		}, []);

		useEffect(() => {
			const promise = tauriEvent.listen('longRunningThread', ({ payload }: { payload: any }) => {
				tauriLogger.info(payload.message);
			});
			return () => { promise.then(unlisten => unlisten()) };
		}, []);
		// system tray events
		useEffect(() => {
			const promise = tauriEvent.listen('systemTray', ({ payload }: { payload: { message: string } }) => {
				const action = payload.message;
				if (action === 'url-play' || action === 'url-queue' || action === 'url-next') {
					setUiAction(action);
				} else if (action === 'timer-set') {
					setUiAction('timer-set');
				} else if (action === 'playlists-tab') {
					setActiveTab('library');
				} else {
					tauriLogger.info(action);
					notifications.show({
						title: t('systemTrayUnhandled'),
						message: action,
						color: 'red'
					});
				}
			});
			return () => { promise.then(unlisten => unlisten()) };
		}, []);

		const checkForUpdate = async () => {
			const update = await tauriUpdater.check();
			if (update) {
				setUpdate(update);
				const color = colorScheme === 'dark' ? 'teal' : 'teal.8';
				notifications.show({
					id: 'UPDATE_NOTIF',
					title: t('updateAvailable', { v: update.version }),
					color,
					message: <>
						<pre>{update.body}</pre>
						<Button color={color} style={{ width: '100%' }} onClick={() => installUpdate(update)}>{t('installAndRelaunch')}</Button>
					</>,
					autoClose: false
				});
			} else {
				tauriLogger.info('No update available');
			}
		};
		const updateInterval = useInterval(checkForUpdate, 6 * 60 * 60 * 1000);

		useEffect(() => {
			void checkForUpdate();
			updateInterval.start();
			return updateInterval.stop;
		}, []);

		// Handle additional app launches (url, etc.)
		useEffect(() => {
			// file arguments are played by the Rust single-instance handler
			const promise = tauriEvent.listen('newInstance', async () => {
				const appWindow = getCurrentWebviewWindow();
				if (!(await appWindow.isVisible())) await appWindow.show();

				if (await appWindow.isMinimized()) {
					await appWindow.unminimize();
					await appWindow.setFocus();
				}
			});
			return () => { promise.then(unlisten => unlisten()) };
		}, []);

		// Drag and drop listener
		useEffect(() => {
			const promise = getCurrentWebview().onDragDropEvent((event) => {
				if (event.payload.type === 'drop') {
					api.invokePlayUris({ uris: event.payload.paths, queue: true });
				}
			});
			return () => { promise.then(unlisten => unlisten()) };
		}, []);

		// Player state change listener
		useEffect(() => {

			api.getState().then(s => setPlayerState(s));

			const promise = tauriEvent.listen('playerStateChanged', ({ payload }: { payload: PlayerState }) => {
				tauriLogger.info(`Player state changed`);
				setPlayerState(payload);
			});
			return () => { promise.then(unlisten => unlisten()) };
		}, []);
	}

	const footerText = 'Introducing the new and improved Music Caster UI! This release brings back drag n drop, and comes with Authenticode.';
	// bump for new announcements
	const announcementNumber = 1;
	// --------------------------
	const showFooter = !announcementsReadLoading && announcementNumber > announcementsRead;

	// hack for global styling the vertical simplebar based on state
	useEffect(() => {
		const el = document.getElementsByClassName('simplebar-vertical')[0];
		if (el instanceof HTMLElement) {
			el.style.marginTop = usingCustomTitleBar ? '100px' : '70px';
			el.style.marginBottom = showFooter ? '50px' : '0px';
		}
	}, [usingCustomTitleBar, showFooter]);

	return (
		<PlayerStateContext.Provider value={playerState}>
			<MusicCasterAPIContext.Provider value={api}>
				{usingCustomTitleBar && <TitleBar />}
				<AppShell padding='xs'
					header={{ height: 0 }}
					footer={{ height: showFooter ? 60 : 0 }}
					// breakpoint 0 removes the "mobile" range entirely so Mantine never swaps to its
					// full-width overlay aside; instead `asideHidden` collapses the aside on narrow
					// viewports and the playback controls move into the Playing tab
					aside={{ width: 320, breakpoint: 0, collapsed: { desktop: asideHidden, mobile: asideHidden } }}
					// lets the css module drop its aside width/offset override while the aside is hidden
					data-aside-hidden={asideHidden || undefined}
					className={classes.appShell}>
					<AppShell.Main>
						{usingCustomTitleBar && <Space h='xl' />}
						<ErrorBoundary FallbackComponent={FallbackAppRender} /*onReset={_details => resetState()} */ onError={(error, info) => tauriLogger.error(`Render error: ${fmtError(error)}${info.componentStack ?? ''}`)}>
							<Tabs value={activeTab} onChange={setActiveTab}>
								<Tabs.List ref={tabsListRef}>
									{asideHidden && <Tabs.Tab value='playing'>{t('Playing')}</Tabs.Tab>}
									<Tabs.Tab value='queue'>{t('Queue')}</Tabs.Tab>
									<Tabs.Tab value='library'>{t('Music Library')}</Tabs.Tab>
								</Tabs.List>
								{asideHidden && (
									<Tabs.Panel value='playing' pt='md'>
										{/* bounded height so PlaybackAside's track info block yields space to the
										    playback controls instead of pushing them below the fold */}
										<div className={classes.playingTab}>
											<PlaybackAside uiAction={uiAction} onUiActionConsumed={() => setUiAction(null)} onInstallUpdate={update ? () => installUpdate(update) : undefined} onArtistClick={searchArtistInLibrary} />
										</div>
									</Tabs.Panel>
								)}
								<Tabs.Panel value='queue' pt='md'>
									<Queue />
								</Tabs.Panel>
								<Tabs.Panel value='library' pt='md'>
									<MusicLibrary search={librarySearch} onSearchChange={setLibrarySearch} />
								</Tabs.Panel>
							</Tabs>
						</ErrorBoundary>
						{/* prevent the footer from covering bottom text of a route view */}
						{showFooter && <Space h={70} />}
					</AppShell.Main>

					{!asideHidden && (
						<AppShell.Aside className={classes.titleBarAdjustedHeight} p='md'>
							<PlaybackAside uiAction={uiAction} onUiActionConsumed={() => setUiAction(null)} onInstallUpdate={update ? () => installUpdate(update) : undefined} onArtistClick={searchArtistInLibrary} />
						</AppShell.Aside>
					)}

					{showFooter &&
						<AppShell.Footer ref={footerRef} p='md' className={classes.footer}>
							{footerText}
							<Button variant='subtle' size='xs' onClick={() => setAnnouncementsRead(announcementNumber)}>
								<ImCross />
							</Button>
						</AppShell.Footer>}
				</AppShell>
			</MusicCasterAPIContext.Provider>
		</PlayerStateContext.Provider>
	);
}
