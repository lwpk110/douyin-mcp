//! Built-in WeChat plugins:
//! - [`WechatMpPlugin`] (`wechat_mp`, alias `mp`): L1 official OpenAPI (`token` ->
//!   `material/add_material` -> `draft/add` -> `freepublish/submit`) with automatic fallback to
//!   L2/L3 `mp.weixin.qq.com` browser session/DOM automation when credentials are absent or
//!   uncertified.
//! - [`WechatChannelsPlugin`] (`wechat_channels`, aliases `channels` / `sph`): L2 protocol
//!   layer + L3 `channels.weixin.qq.com` CDP DOM fallback with QR/risk-control pause/resume.

pub mod channels;
pub mod mp;

pub use channels::{
    ChannelsContentPayload, ChannelsDomDriver, ChannelsProtocolTransport, ChannelsPublishOutcome,
    StubChannelsDomDriver, UnavailableChannelsProtocolTransport, WechatChannelsPlugin,
    WECHAT_CHANNELS_ALIASES, WECHAT_CHANNELS_PLATFORM_ID, WECHAT_CHANNELS_URL,
};
pub use mp::{
    markdown_to_wechat_html, StubWechatMpDomDriver, UnavailableWechatMpProtocolTransport,
    WechatMpDomDriver, WechatMpOfficialConfig, WechatMpPayload, WechatMpPlugin,
    WechatMpProtocolTransport, WechatMpPublishOutcome, WECHAT_MP_ALIASES,
    WECHAT_MP_DEFAULT_API_BASE, WECHAT_MP_PLATFORM_ID, WECHAT_MP_WEB_URL,
};
