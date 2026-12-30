// SPDX-License-Identifier: AGPL-3.0-only
// The original USB/IP device without its threads: requests go in as wire
// bytes, and the reply thread's steps run on demand.
#include <cstring>
#include <list>
#define private public
#include "usbip/vds_usbip_device.hh"
#undef private
using namespace vds::usbip;
using u8 = std::uint8_t;

namespace {
struct Usb final : DaemonChannel {
  std::vector<u8> out;
  Device device{*this, nullptr, "test"};
  void put(u8 tag, std::span<const u8> bytes) {
    const auto size = static_cast<std::uint32_t>(bytes.size());
    out.push_back(tag);
    for (int i = 0; i < 4; ++i) out.push_back(static_cast<u8>(size >> (8 * i)));
    out.insert(out.end(), bytes.begin(), bytes.end());
  }
  bool write_frame(std::uint16_t type, std::span<const u8> payload) override {
    put(static_cast<u8>(type), payload);
    return true;
  }
};
std::uint32_t word(const u8 *p) { std::uint32_t v; std::memcpy(&v, p, 4); return from_be32(v); }
}

extern "C" {
Usb *cpp_usb_new(std::uint32_t profile) {
  auto *u = new Usb;
  u->device.set_profile(profile);
  return u;
}
void cpp_usb_free(Usb *u) { delete u; }
void cpp_usb_request(Usb *u, const u8 *p, std::size_t n) {
  CmdSubmit cmd{};
  std::memcpy(&cmd, p, sizeof(cmd));
  cmd.base.command = word(p); cmd.base.seqnum = word(p + 4);
  cmd.base.direction = word(p + 12); cmd.base.ep = word(p + 16);
  if (cmd.base.command == kCmdUnlink) {
    CmdUnlink unlink{};
    std::memcpy(&unlink, &cmd, sizeof(unlink));
    unlink.unlink_seqnum = word(p + 20);
    u->device.handle_unlink(unlink);
    return;
  }
  cmd.transfer_buffer_length = static_cast<std::int32_t>(word(p + 24));
  cmd.number_of_packets = static_cast<std::int32_t>(word(p + 32));
  const u8 *cursor = p + 48;
  std::vector<u8> data;
  if (cmd.base.direction == kDirOut) {
    data.assign(cursor, cursor + cmd.transfer_buffer_length);
    cursor += cmd.transfer_buffer_length;
  }
  std::vector<IsoPacketDescriptor> iso;
  for (; cursor < p + n; cursor += 16) iso.push_back({word(cursor), word(cursor + 4), 0, 0});
  u->device.handle_submit(cmd, std::move(data), std::move(iso));
}
void cpp_usb_frame(Usb *u, std::uint16_t type, const u8 *p, std::size_t n) { u->device.handle_daemon_frame(type, {p, n}); }
void cpp_usb_reset(Usb *u) { u->device.reset_state(); }
// One step of completion_loop: -1 idle, >0 nanoseconds to wait, 0 replied.
std::int64_t cpp_usb_next(Usb *u) {
  auto &d = u->device;
  if (d.completions_.empty()) return -1;
  const auto now = Device::Clock::now();
  if (d.completions_.front().timed && now < d.completions_.front().ready)
    return (d.completions_.front().ready - now).count();
  auto urb = std::move(d.completions_.front());
  d.completions_.pop_front();
  const bool ok = urb.kind == Device::Kind::Submit && urb.status == 0;
  if (ok && urb.deliver == Device::Deliver::IsoIn) d.fill_iso_in_locked(urb);
  if (ok && urb.deliver == Device::Deliver::IsoOut) d.deliver_iso_out(urb);
  u->put(255, Device::serialize(urb));
  return 0;
}
std::size_t cpp_usb_take(Usb *u, u8 *out, std::size_t cap) {
  const auto size = u->out.size();
  if (size > cap) std::abort();
  if (size) std::memcpy(out, u->out.data(), size);
  u->out.clear();
  return size;
}
}
