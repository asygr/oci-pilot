/** Address machines use to reach this panel, and whether they can. */
export const PANEL_URL = window.location.origin + window.location.pathname.replace(/\/$/, '')
export const LOCAL_ORIGIN = /^https?:\/\/(localhost|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(window.location.origin)
