import { useEffect, useRef, useState } from 'react';

/** Whether an element is on the screen, and whether things may move. */
export function useScene<T extends Element>(margin = '-12% 0px') {
  const ref = useRef<T>(null);
  const [isShown, setIsShown] = useState(false);
  const [isStill, setIsStill] = useState(false);

  useEffect(() => {
    const asked = window.matchMedia('(prefers-reduced-motion: reduce)');
    const tell = () => setIsStill(asked.matches);
    tell();
    asked.addEventListener('change', tell);
    const watch = new IntersectionObserver(
      ([entry]) => setIsShown(entry?.isIntersecting ?? false),
      { rootMargin: margin },
    );
    if (ref.current) watch.observe(ref.current);
    return () => {
      asked.removeEventListener('change', tell);
      watch.disconnect();
    };
  }, [margin]);

  return { ref, isShown, isStill };
}
