/** The first right click can arrive while the browser preview's menu chunk
 * is still loading. Keep only the most recent request until it is consumed. */
export const menuPoint = { x: 0, y: 0, pending: false };
