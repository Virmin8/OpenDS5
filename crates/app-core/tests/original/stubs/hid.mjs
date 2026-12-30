// SPDX-License-Identifier: AGPL-3.0-only
// Stands in for node-hid.
export const hid = { list: [] };
export default { devices: () => hid.list };
