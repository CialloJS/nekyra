// QQ 头像地址：拿号码直接拼腾讯的 qlogo 接口，不经后端转发。
//
// 个人头像 `https://q1.qlogo.cn/g?b=qq&nk=<QQ号>&s=<尺寸>`；
// 备用 `https://q2.qlogo.cn/headimg_dl?dst_uin=<QQ号>&spec=<尺寸>`（q1 偶发 502）；
// 群头像是另一套 `https://p.qlogo.cn/gh/<群号>/<群号>/<尺寸>`。
//
// 尺寸只认几档：0 / 40 / 100 / 140 / 640，传别的会被当成非法参数，所以这里收窄成联合类型。

export type AvatarSize = 40 | 100 | 140 | 640

/** 个人头像，主接口。 */
export function userAvatar(uin: number, size: AvatarSize = 140): string {
  return `https://q1.qlogo.cn/g?b=qq&nk=${uin}&s=${size}`
}

/** 个人头像，备用接口：主接口拉不到时换这个域名再试一次。 */
export function userAvatarFallback(uin: number, size: AvatarSize = 140): string {
  return `https://q2.qlogo.cn/headimg_dl?dst_uin=${uin}&spec=${size}`
}

/**
 * 群头像：群号在路径里出现两遍，这是它接口的固定形态。
 *
 * 尺寸固定用 `0`（原图），**不能**用 40/100/140/640 —— 那几档是服务端把原图
 * 重新编码成 JPEG 返回的，JPEG 没有透明通道，原图圆角以外的透明区域会被填成
 * 白色。群头像一旦是「圆角方块 + 四周留白」，白色缩略图上就浮出一圈白边，
 * 纯 CSS 修不掉（那是图片像素）。
 *
 * 实测（群 1027131254）：
 *   /100 -> 96×96 image/jpeg，四角 (255,255,255)  ← 白边来源
 *   /0   -> 96×96 image/png ，四角 alpha=0        ← 原图，透明
 * 原图若是 JPEG（满幅照片类群头像）则本来就没有留白，传 0 也照样满幅。
 */
export function groupAvatar(group: number): string {
  return `https://p.qlogo.cn/gh/${group}/${group}/0`
}
