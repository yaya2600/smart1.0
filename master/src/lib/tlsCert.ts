// TLS 证书热加载的前端校验。
//
// 只做格式层面的快速检查，真正的解析、公钥匹配与有效期校验由 teamserver
// （POST /api/v1/listeners/{name}/tls-cert）完成，错误会以 400 返回。
// 前端提前拦截明显缺段的粘贴内容，避免把整段表单发给服务端再报错。

/** 证书 PEM 必须包含的起始行。 */
const CERT_BEGIN = "-----BEGIN CERTIFICATE-----";

/** 证书 PEM 必须包含的结束行。 */
const CERT_END = "-----END CERTIFICATE-----";

/** 私钥 PEM 的结束行；覆盖 PKCS#8 与 RSA/EC 等带算法名前缀的写法。 */
const KEY_END = /-----END (?:[A-Z]+ )?PRIVATE KEY-----/;

/** 私钥 PEM 必须包含的通用标识（覆盖 BEGIN RSA/EC/PRIVATE KEY）。 */
const KEY_MARKER = "PRIVATE KEY";

/** 校验结果：合法时 ok=true；失败时给出字段与中文原因。 */
export type TlsCertValidation =
  | { ok: true }
  | { ok: false; field: "cert" | "key"; message: string };

/**
 * 校验证书与私钥 PEM 的基本结构。
 *
 * @param certPem 证书链文本
 * @param keyPem 私钥文本
 * @returns 合法标记或首个错误
 */
export function validateTlsCert(certPem: string, keyPem: string): TlsCertValidation {
  const cert = certPem.trim();
  const key = keyPem.trim();
  if (!cert) {
    return { ok: false, field: "cert", message: "请粘贴服务器证书 PEM" };
  }
  if (!cert.includes(CERT_BEGIN) || !cert.includes(CERT_END)) {
    return {
      ok: false,
      field: "cert",
      message: "证书格式不正确：缺少 BEGIN/END CERTIFICATE 段",
    };
  }
  if (!key) {
    return { ok: false, field: "key", message: "请粘贴与证书匹配的私钥 PEM" };
  }
  if (!key.includes(KEY_MARKER) || !KEY_END.test(key)) {
    return {
      ok: false,
      field: "key",
      message: "私钥格式不正确：缺少 PRIVATE KEY 段",
    };
  }
  return { ok: true };
}