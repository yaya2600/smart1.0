//! 旧信封序列化兼容所需的事件族与子事件编码。
//!
//! 运行期事件已改为 [`crate::app_event::AppEvent`]；这里只保留其 `Serialize`
//! 还原 `Head.Event` / `Body.SubEvent` 时实际引用的编码，数值与旧 Havoc 协议一致。

macro_rules! numeric_code {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$variant_meta:meta])*
                $variant:ident = $value:literal
            ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $vis enum $name {
            $(
                $(#[$variant_meta])*
                $variant,
            )+
        }

        impl $name {
            /// 返回写入旧信封的数值编码。
            #[must_use]
            pub const fn as_u32(self) -> u32 {
                match self {
                    $(Self::$variant => $value),+
                }
            }
        }
    };
}

numeric_code! {
    /// 事件族编码，对应旧信封 `Head.Event`。
    pub enum EventCode {
        /// 监听器生命周期事件。
        Listener = 0x2,
        /// 凭据变更事件。
        Credentials = 0x3,
        /// 载荷构建控制台事件。
        Gate = 0x5,
        /// Agent 会话与任务事件。
        Session = 0x7,
        /// 团队服务端日志与数据库状态事件。
        Teamserver = 0x10,
    }
}

numeric_code! {
    /// `Listener` 事件族子事件编码，对应旧信封 `Body.SubEvent`。
    pub enum ListenerCode {
        /// 新建监听器。
        New = 0x1,
        /// 更新监听器配置。
        Edit = 0x2,
        /// 删除监听器。
        Remove = 0x3,
        /// 监听器启停标记。
        Mark = 0x4,
        /// 监听器生命周期错误。
        Error = 0x5,
    }
}

numeric_code! {
    /// `Credentials` 事件族子事件编码。
    pub enum CredentialsCode {
        /// 新增凭据记录。
        Add = 0x1,
    }
}

numeric_code! {
    /// `Gate` 事件族子事件编码。
    pub enum GateCode {
        /// 载荷构建控制台消息。
        BuildPayload = 0x2,
    }
}

numeric_code! {
    /// `Session` 事件族子事件编码。
    pub enum SessionCode {
        /// 新 agent 首次上线。
        AgentNew = 0x1,
        /// agent 下线或删除。
        AgentRemove = 0x2,
        /// 操作台向 agent 下发任务。
        AgentTask = 0x3,
        /// agent 任务回执。
        AgentResponse = 0x4,
        /// agent 在线状态更新。
        AgentUpdate = 0x5,
        /// 已有 agent 重新注册会话。
        AgentReregistered = 0x6,
    }
}

numeric_code! {
    /// `Teamserver` 事件族子事件编码。
    pub enum TeamserverCode {
        /// 服务端运行日志。
        Log = 0x1,
        /// 数据库探活连续失败、进入降级模式。
        DatabaseDegraded = 0x3,
        /// 数据库探活恢复。
        DatabaseRecovered = 0x4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_family_codes_match_legacy_wire() {
        let cases = [
            (EventCode::Listener, 0x2_u32),
            (EventCode::Credentials, 0x3),
            (EventCode::Gate, 0x5),
            (EventCode::Session, 0x7),
            (EventCode::Teamserver, 0x10),
        ];
        for (variant, expected) in cases {
            assert_eq!(variant.as_u32(), expected, "EventCode::{variant:?} 线值");
        }
    }

    #[test]
    fn listener_codes_match_legacy_wire() {
        let cases = [
            (ListenerCode::New, 0x1_u32),
            (ListenerCode::Edit, 0x2),
            (ListenerCode::Remove, 0x3),
            (ListenerCode::Mark, 0x4),
            (ListenerCode::Error, 0x5),
        ];
        for (variant, expected) in cases {
            assert_eq!(variant.as_u32(), expected, "ListenerCode::{variant:?} 线值");
        }
    }

    #[test]
    fn credentials_and_gate_codes_match_legacy_wire() {
        assert_eq!(CredentialsCode::Add.as_u32(), 0x1_u32);
        assert_eq!(GateCode::BuildPayload.as_u32(), 0x2_u32);
    }

    #[test]
    fn session_codes_match_legacy_wire() {
        let cases = [
            (SessionCode::AgentNew, 0x1_u32),
            (SessionCode::AgentRemove, 0x2),
            (SessionCode::AgentTask, 0x3),
            (SessionCode::AgentResponse, 0x4),
            (SessionCode::AgentUpdate, 0x5),
            (SessionCode::AgentReregistered, 0x6),
        ];
        for (variant, expected) in cases {
            assert_eq!(variant.as_u32(), expected, "SessionCode::{variant:?} 线值");
        }
    }

    #[test]
    fn teamserver_codes_match_legacy_wire() {
        let cases = [
            (TeamserverCode::Log, 0x1_u32),
            (TeamserverCode::DatabaseDegraded, 0x3),
            (TeamserverCode::DatabaseRecovered, 0x4),
        ];
        for (variant, expected) in cases {
            assert_eq!(variant.as_u32(), expected, "TeamserverCode::{variant:?} 线值");
        }
    }
}
