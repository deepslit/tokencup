import { createContext, useContext } from "react";

/** Set by KeptPages around each kept page: the page reports here once its primary data is rendered
 *  (`useRouteReady`). KeptPages marks visits with it, and freezes a page pre-rendered at idle only once it has
 *  something to show. */
export const PageReady = createContext<(() => void) | null>(null);

/** True while the page is on screen; false while it is kept off screen (pre-rendered at idle, or awake after a
 *  visit). Outside KeptPages: true. */
export const PageShown = createContext(true);
export const usePageShown = () => useContext(PageShown);

/** True when the page mounted after it had been shown before (KeptPages unmounts pages left for a while) or mounted
 *  off screen: entrance animations stay off, as for a page revealed again (motion's `initial`; CSS uses
 *  data-kept="again"). */
export const PageAgain = createContext(false);
