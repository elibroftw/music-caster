import { expect } from 'chai';
import { SEEK_STEP, VOLUME_STEP, clampVolume, seekTarget, stepVolume, volumeFromDigit, wheelDirection } from '../../src/common/shortcuts.ts';

describe('volume shortcuts', () => {
	it('steps by the documented 5% and stops at the bounds', () => {
		expect(stepVolume(50, 1)).to.equal(50 + VOLUME_STEP);
		expect(stepVolume(50, -1)).to.equal(50 - VOLUME_STEP);
		expect(stepVolume(98, 1)).to.equal(100);
		expect(stepVolume(2, -1)).to.equal(0);
	});

	it('clamps values that are already out of range', () => {
		expect(clampVolume(-20)).to.equal(0);
		expect(clampVolume(140)).to.equal(100);
		expect(clampVolume(35)).to.equal(35);
	});

	it('maps the digit keys to 10% increments', () => {
		expect(volumeFromDigit(0)).to.equal(0);
		expect(volumeFromDigit(3)).to.equal(30);
		expect(volumeFromDigit(9)).to.equal(90);
	});
});

describe('seek shortcuts', () => {
	it('moves forward and backward by the scrubbing delta', () => {
		expect(seekTarget(100, SEEK_STEP, 300)).to.equal(105);
		expect(seekTarget(100, -SEEK_STEP, 300)).to.equal(95);
	});

	it('stays inside the track', () => {
		expect(seekTarget(2, -SEEK_STEP, 300)).to.equal(0);
		expect(seekTarget(298, SEEK_STEP, 300)).to.equal(300);
	});

	it('does nothing before a length is known', () => {
		expect(seekTarget(10, SEEK_STEP, 0)).to.equal(10);
		expect(seekTarget(10, SEEK_STEP, null as unknown as number)).to.equal(10);
	});
});

describe('wheelDirection', () => {
	it('treats scrolling up as up', () => {
		expect(wheelDirection(-100)).to.equal(1);
		expect(wheelDirection(-1)).to.equal(1);
		expect(wheelDirection(100)).to.equal(-1);
	});

	it('ignores horizontal scrolling and pinch gestures', () => {
		expect(wheelDirection(0)).to.equal(0);
		expect(wheelDirection(Number.NaN)).to.equal(0);
	});
});
