import { resolveObjectURL } from 'node:buffer';

// happy-dom exposes inert observers. Only deliver entries backed by a real
// layout; schedule on mutations rather than polling idle anchors.
export function observeLayout() {
	const observers = new Set<LayoutObserver>();
	let scheduled = false;
	function schedule() {
		if (scheduled || !observers.size) return;
		scheduled = true;
		requestAnimationFrame(() => {
			scheduled = false;
			for (const observer of [...observers]) observer.update();
		});
	}
	class LayoutObserver extends IntersectionObserver {
		private targets = new Map<Element, number>();
		constructor(private callback: IntersectionObserverCallback, private options: IntersectionObserverInit = {}) {
			super(callback, options);
		}
		observe(target: Element) {
			this.targets.set(target, -1);
			observers.add(this);
			schedule();
		}
		unobserve(target: Element) {
			this.targets.delete(target);
			if (!this.targets.size) observers.delete(this);
		}
		disconnect() {
			this.targets.clear();
			observers.delete(this);
		}
		update() {
			const { root, rootMargin = '0px', threshold = 0 } = this.options;
			const rect = root instanceof Element ? root.getBoundingClientRect() : new DOMRect(0, 0, innerWidth, innerHeight);
			const [t, r = t, b = t, l = r] = rootMargin.trim().split(/\s+/).map(v => parseFloat(v) * (v.endsWith('%') ? rect.width / 100 : 1));
			const bounds = new DOMRect(rect.x - l, rect.y - t, rect.width + l + r, rect.height + t + b);
			const entries: IntersectionObserverEntry[] = [];
			const thresholds = Array.isArray(threshold) ? threshold : [threshold];
			for (const [target, last] of this.targets) {
				const box = target.getBoundingClientRect();
				const x = Math.max(box.left, bounds.left), y = Math.max(box.top, bounds.top);
				const w = Math.max(0, Math.min(box.right, bounds.right) - x);
				const h = Math.max(0, Math.min(box.bottom, bounds.bottom) - y);
				// Edge-adjacent and zero-area targets can intersect too.
				const isIntersecting = target.isConnected && (box.width > 0 || box.height > 0)
					&& x <= Math.min(box.right, bounds.right) && y <= Math.min(box.bottom, bounds.bottom);
				const ratio = box.width && box.height ? w * h / (box.width * box.height) : Number(isIntersecting);
				let bucket = 0;
				if (isIntersecting) {
					bucket = 1;
					for (const threshold of thresholds) if (ratio >= threshold) bucket++;
				}
				if (last === bucket) continue;
				this.targets.set(target, bucket);
				entries.push({ target, time: performance.now(), rootBounds: bounds, boundingClientRect: box,
					intersectionRect: new DOMRect(x,y,w,h), intersectionRatio: ratio, isIntersecting });
			}
			if (entries.length) this.callback(entries, this);
		}
	}
	window.IntersectionObserver = globalThis.IntersectionObserver = LayoutObserver;
	new MutationObserver(schedule).observe(document, { attributes: true, childList: true, subtree: true, characterData: true });
	window.addEventListener('resize', schedule);
	document.addEventListener('toggle', schedule, true);
}

// Blob URLs are local to this worker. Read metadata, never start playback.
export function observeMedia() {
	const seen = new WeakMap<Element, string>();
	async function inspect(element: HTMLImageElement | HTMLVideoElement) {
		const url = element.src;
		if (!url.startsWith('blob:') || seen.get(element) === url) return;
		seen.set(element, url);
		const blob = resolveObjectURL(url);
		if (!blob) return;
		const current = () => element.isConnected && element.src === url;
		try {
			const data = await blob.arrayBuffer();
			if (element instanceof HTMLImageElement) {
				if (!['image/png','image/jpeg','image/webp','image/gif'].includes(blob.type)) return;
				const { width, height } = await new Bun.Image(data).metadata();
				if (!current()) return;
				Object.defineProperties(element, {
					naturalWidth: { configurable: true, value: width },
					naturalHeight: { configurable: true, value: height },
					complete: { configurable: true, value: true },
				});
				element.dispatchEvent(new Event('load'));
			} else {
				const { Input, BufferSource, WEBM, MP4 } = await import('mediabunny');
				const input = new Input({ formats: [WEBM, MP4], source: new BufferSource(data) });
				try {
					const track = await input.getPrimaryVideoTrack();
					if (!track) return;
					const width = await track.getDisplayWidth(), height = await track.getDisplayHeight();
					if (!current()) return;
					Object.defineProperties(element, {
						videoWidth: { configurable: true, value: width },
						videoHeight: { configurable: true, value: height },
					});
					element.dispatchEvent(new Event('loadedmetadata'));
				} finally { input.dispose(); }
			}
		} catch (error) {
			console.debug('media error',error);
			if (current()) element.dispatchEvent(new Event('error'));
		}
	}
	new MutationObserver(records => {
		for (const record of records) {
			for (const node of record.type === 'attributes' ? [record.target] : record.addedNodes) {
				if (node instanceof HTMLImageElement || node instanceof HTMLVideoElement) void inspect(node);
				else if (node instanceof Element) {
					for (const media of node.querySelectorAll<HTMLImageElement | HTMLVideoElement>('img, video')) void inspect(media);
				}
			}
		}
	}).observe(document, { childList: true, subtree: true, attributes: true, attributeFilter: ['src'] });
}
