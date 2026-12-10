/** @file pure helpers behind the in-window keyboard shortcuts (see the README shortcut table) */

/** volume change per key press or scroll notch; matches the daemon's `volume_delta` default */
export const VOLUME_STEP = 5;
/** seconds moved by J / L and by scrolling over the progress bar; matches the daemon's `scrubbing_delta` default */
export const SEEK_STEP = 5;

/** keep a volume inside the daemon's 0-100 range */
export function clampVolume(volume: number): number {
	return Math.min(100, Math.max(0, volume));
}

/** volume after one step in `direction` (1 = louder, -1 = quieter) */
export function stepVolume(volume: number, direction: 1 | -1): number {
	return clampVolume(volume + VOLUME_STEP * direction);
}

/** the digits 0-9 set the volume in 10% increments, so `0` mutes for the Ctrl+M toggle to undo */
export function volumeFromDigit(digit: number): number {
	return clampVolume(digit * 10);
}

/** seek target for a relative move, kept inside the track */
export function seekTarget(position: number, delta: number, trackLength: number): number {
	// an unknown length means there is nothing to seek within
	if (!(trackLength > 0)) return position;
	return Math.min(Math.max(position + delta, 0), Math.floor(trackLength));
}

/** direction of a wheel event, or 0 for horizontal scrolling and trackpad pinch gestures */
export function wheelDirection(deltaY: number): 1 | -1 | 0 {
	if (!Number.isFinite(deltaY) || deltaY === 0) return 0;
	return deltaY < 0 ? 1 : -1;
}
