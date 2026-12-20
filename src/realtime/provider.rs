//! The selected protocol and billing route belong to the caller. A model
//! name alone must never switch credentials, hosts or billing modes.
use super::*;

pub const BAILIAN_MODEL: &str = "qwen3.8-omni-flash-realtime";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Provider {
    #[default]
    OpenAi,
    BailianTokenPlan,
    BailianPayAsYouGo,
}

impl Provider {
    pub fn is_bailian(self) -> bool {
        self != Self::OpenAi
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI Realtime",
            Self::BailianTokenPlan => "百炼 Token Plan",
            Self::BailianPayAsYouGo => "百炼按量计费",
        }
    }

    pub fn endpoint_hint(self) -> &'static str {
        match self {
            Self::OpenAi => "wss://主机/v1/realtime",
            Self::BailianTokenPlan => {
                "wss://token-plan.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime"
            }
            Self::BailianPayAsYouGo => {
                "wss://<业务空间ID>.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime"
            }
        }
    }

    pub fn validate_http(self, settings: &Settings) -> Result<()> {
        if self.is_bailian() {
            let url = crate::assistant::endpoint(&settings.endpoint)?;
            self.check_route(&url, settings)?;
        }
        Ok(())
    }

    fn check_route(self, url: &Url, settings: &Settings) -> Result<()> {
        let host = url
            .host_str()
            .context("请填写百炼服务地址")?
            .trim_end_matches('.');
        let token_plan = host.starts_with("token-plan.");
        let official = host.ends_with(".maas.aliyuncs.com")
            || host.ends_with(".maas.qianwenaiapi.com")
            || matches!(
                host,
                "dashscope.aliyuncs.com" | "dashscope-intl.aliyuncs.com"
            );
        let key = settings.key.trim();
        ensure!(!settings.model.trim().is_empty(), "请填写百炼模型名");
        ensure!(!key.is_empty(), "请填写百炼 API Key");
        if official {
            ensure!(
                !host.starts_with("workspaceid."),
                "请将 WorkspaceId 替换成实际业务空间 ID"
            );
            match self {
                Self::BailianTokenPlan => {
                    ensure!(token_plan, "Token Plan 需要套餐专属地址，不会转按量计费");
                    ensure!(
                        key.starts_with("sk-sp-"),
                        "请填写 Token Plan 专属 API Key（sk-sp- 开头）"
                    );
                }
                Self::BailianPayAsYouGo => {
                    ensure!(
                        !token_plan && !key.starts_with("sk-sp-"),
                        "按量计费不能使用 Token Plan 地址或密钥"
                    );
                }
                Self::OpenAi => {}
            }
        }
        Ok(())
    }

    pub(super) fn request(self, settings: &Settings) -> Result<Request<()>> {
        if !self.is_bailian() {
            return super::request(settings);
        }
        let mut url = Url::parse(settings.endpoint.trim()).context("请填写完整的百炼实时地址")?;
        self.check_route(&url, settings)?;
        ensure!(
            matches!(url.scheme(), "wss" | "ws"),
            "百炼实时接口需要 WebSocket 地址，请填写 wss:// 开头的 Endpoint"
        );
        if url.query().is_some() {
            let mut pairs = url.query_pairs();
            ensure!(
                pairs
                    .next()
                    .is_some_and(|(k, v)| k == "model" && v == settings.model.trim())
                    && pairs.next().is_none(),
                "实时地址仅可附带与模型名一致的 model 参数"
            );
            url.set_query(None);
        }
        if url.path() == "/" {
            url.set_path("/api-ws/v1/realtime");
        }
        ensure!(
            !url.path().contains("/compatible-mode/"),
            "请填写百炼 Realtime 地址，不能使用问答接口路径"
        );
        super::request(&Settings {
            endpoint: url.into(),
            ..settings.clone()
        })
    }
}

pub fn validate(provider: Provider, settings: &Settings) -> Result<()> {
    provider.request(settings).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Provider::*;

    #[test]
    fn billing_modes_never_fall_back_or_replace_a_custom_host() {
        let mut config = Settings {
            endpoint: BailianTokenPlan.endpoint_hint().to_owned(),
            key: "sk-sp-test".to_owned(),
            model: "custom-omni".to_owned(),
        };
        let req = BailianTokenPlan.request(&config).unwrap();
        assert_eq!(req.uri().query(), Some("model=custom-omni"));
        assert!(req.headers()["authorization"].is_sensitive());
        assert!(validate(BailianPayAsYouGo, &config).is_err());
        config.key = "sk-ordinary".into();
        assert!(validate(BailianTokenPlan, &config).is_err());
        config.endpoint =
            "wss://llm-a.cn-beijing.maas.aliyuncs.com/api-ws/v1/realtime?model=custom-omni".into();
        assert!(validate(BailianTokenPlan, &config).is_err());
        assert_eq!(
            BailianPayAsYouGo.request(&config).unwrap().uri().query(),
            Some("model=custom-omni")
        );
        config.endpoint = "wss://example.invalid/private/realtime".into();
        for p in [BailianTokenPlan, BailianPayAsYouGo] {
            let req = p.request(&config).unwrap();
            assert_eq!(req.uri().host(), Some("example.invalid"));
            assert_eq!(req.uri().path(), "/private/realtime");
        }
        for url in [
            "wss://a.example?model=other",
            "wss://a.example?key=private",
            "ws://a.example",
            "https://a.example",
        ] {
            config.endpoint = url.into();
            assert!(validate(BailianPayAsYouGo, &config).is_err());
        }
        config.endpoint =
            "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1".into();
        assert!(BailianPayAsYouGo.validate_http(&config).is_err());
        config.key = "sk-sp-private".into();
        assert!(BailianTokenPlan.validate_http(&config).is_ok());
        config.endpoint = "https://dashscope.aliyuncs.com/compatible-mode/v1".into();
        assert!(BailianTokenPlan.validate_http(&config).is_err());
        assert!(BailianPayAsYouGo.validate_http(&config).is_err());
    }
}
