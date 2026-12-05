//! GenerationStream — 一次生成的流句柄：既是一段段的事件流，又能给出拼好的完整回复
//!
//! 聚合在这里，不在调用方：每个事件流经句柄时先被 ReplyAccumulator 攒下，
//! 再原样交给读它的人（逐字不丢）。调用方可以边读边播增量，读到最后 finish()
//! 拿完整回复；中途停下（取消 / 出错）时 into_reply() 取「到此刻为止」的部分。
//! 重试不在这里：建连失败与流中断的重试都归调用方（loop 层），句柄只管
//! 一次调用之内的事。

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::{Stream, StreamExt};

use crate::provider::error::ProviderError;
use crate::provider::event::{GenerationEvent, GenerationEventStream};
use crate::vocabulary::usage::Usage;

/// 一次模型调用的完整回复：流事件聚合后的成品
#[derive(Debug, Clone, PartialEq)]
pub struct AssistantReply {
    pub text: String,
    pub thinking: String,
    /// 思考签名（Anthropic 系）：没收到就是 None
    pub thinking_signature: Option<String>,
    /// 按模型给出的顺序（Begin 序）；End 缺失的残槽也计入，不静默丢失
    pub tool_calls: Vec<ToolCall>,
    /// 服务商的用量回报：没给 Done 就是 None
    pub usage: Option<Usage>,
}

/// 模型发起的一次工具调用。arguments 是原始 JSON 字符串——解析与校验归调用方
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// 事件碎片边过边攒：文本、思考、签名直接拼，工具调用按槽位
///（Begin 开槽、Delta 按 id 拼参、End 收槽），用量取 Done 的那一份。
/// 分槽是因为一步可能并发多个调用（deepseek Responses 恒并行，官方文档明说
/// parallel_tool_calls 参数被忽略）——单槽会在并行流下把前一个调用的参数静默丢弃
struct ReplyAccumulator {
    text: String,
    thinking: String,
    thinking_signature: String,
    /// 已开未收的槽
    pending: Vec<ToolCall>,
    /// 已收口的调用，Begin 序
    tool_calls: Vec<ToolCall>,
    usage: Option<Usage>,
}

impl ReplyAccumulator {
    fn absorb(&mut self, event: &GenerationEvent) {
        match event {
            GenerationEvent::TextDelta { text } => self.text.push_str(text),
            GenerationEvent::ThinkingDelta { text } => self.thinking.push_str(text),
            GenerationEvent::ThinkingSignature { signature } => {
                self.thinking_signature.push_str(signature)
            }
            GenerationEvent::ToolCallBegin { id, name } => self.pending.push(ToolCall {
                id: id.clone(),
                name: name.clone(),
                arguments: String::new(),
            }),
            GenerationEvent::ToolCallDelta { id, args_json } => {
                // id 匹配优先；空 id（个别 provider 不带）兜底拼到最后开的槽
                let slot = if id.is_empty() {
                    self.pending.last_mut()
                } else {
                    self.pending.iter_mut().rev().find(|call| call.id == *id)
                };
                if let Some(call) = slot {
                    call.arguments.push_str(args_json);
                }
            }
            GenerationEvent::ToolCallEnd { id } => {
                // 空 id = 全部收口（Chat 协议 finish_reason 语义）；非空按 id 收。
                // 收出的顺序 = Begin 序，与请求回传顺序一致
                let mut i = 0;
                while i < self.pending.len() {
                    if id.is_empty() || self.pending[i].id == *id {
                        self.tool_calls.push(self.pending.remove(i));
                    } else {
                        i += 1;
                    }
                }
            }
            GenerationEvent::Done { usage } => self.usage = Some(*usage),
        }
    }

    fn finish(mut self) -> AssistantReply {
        // 收口：残槽（End 事件缺失——流被取消或异常中断时）也计入，避免静默丢失
        self.tool_calls.append(&mut self.pending);
        AssistantReply {
            text: self.text,
            thinking: self.thinking,
            thinking_signature: (!self.thinking_signature.is_empty())
                .then_some(self.thinking_signature),
            tool_calls: self.tool_calls,
            usage: self.usage,
        }
    }
}

/// 一次生成的流句柄：Stream 的每个 item 原样透传，同时攒成完整回复
pub struct GenerationStream {
    inner: GenerationEventStream,
    acc: ReplyAccumulator,
    /// inner 已给出 None：之后再 poll 不保证安全，finish 据此不再读
    exhausted: bool,
}

impl GenerationStream {
    pub fn new(inner: GenerationEventStream) -> Self {
        Self {
            inner,
            acc: ReplyAccumulator {
                text: String::new(),
                thinking: String::new(),
                thinking_signature: String::new(),
                pending: Vec::new(),
                tool_calls: Vec::new(),
                usage: None,
            },
            exhausted: false,
        }
    }

    /// 把剩下的流读完，返回拼好的完整回复；错误照旧透传。
    /// 流已经读到头（next 已给出 None）就不再 poll，直接交回复
    pub async fn finish(mut self) -> Result<AssistantReply, ProviderError> {
        while !self.exhausted {
            match self.next().await {
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error),
                None => self.exhausted = true,
            }
        }
        Ok(self.acc.finish())
    }

    /// 就地取出已攒下的回复，不再读流——取消 / 流中断的收尾要的是「到此刻为止」
    pub fn into_reply(self) -> AssistantReply {
        self.acc.finish()
    }
}

impl Stream for GenerationStream {
    type Item = Result<GenerationEvent, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(event))) => {
                this.acc.absorb(&event);
                Poll::Ready(Some(Ok(event)))
            }
            Poll::Ready(None) => {
                this.exhausted = true;
                Poll::Ready(None)
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    /// 脚本化事件流：事件原样透传（读两条验证），finish 把文本、思考、签名、
    /// 工具调用（含 End 缺失的残槽）、用量全部拼对
    #[tokio::test]
    async fn finish_assembles_text_thinking_signature_tool_calls_and_usage() {
        let usage = Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        };
        let script = vec![
            Ok(GenerationEvent::TextDelta { text: "你".into() }),
            Ok(GenerationEvent::TextDelta { text: "好".into() }),
            Ok(GenerationEvent::ThinkingDelta {
                text: "想一想".into(),
            }),
            Ok(GenerationEvent::ThinkingSignature {
                signature: "sig-1".into(),
            }),
            Ok(GenerationEvent::ToolCallBegin {
                id: "c1".into(),
                name: "read_file".into(),
            }),
            Ok(GenerationEvent::ToolCallDelta {
                id: "c1".into(),
                args_json: "{\"path\":".into(),
            }),
            Ok(GenerationEvent::ToolCallDelta {
                id: "c1".into(),
                args_json: "\"a.rs\"}".into(),
            }),
            Ok(GenerationEvent::ToolCallEnd { id: "c1".into() }),
            // 第二个调用没等到 End：残槽也要进回复
            Ok(GenerationEvent::ToolCallBegin {
                id: "c2".into(),
                name: "grep".into(),
            }),
            Ok(GenerationEvent::ToolCallDelta {
                id: "c2".into(),
                args_json: "{}".into(),
            }),
            Ok(GenerationEvent::Done { usage }),
        ];
        let mut handle = GenerationStream::new(Box::pin(stream::iter(script)));

        assert!(
            matches!(
                handle.next().await,
                Some(Ok(GenerationEvent::TextDelta { text })) if text == "你"
            ),
            "第一条事件原样透传"
        );
        assert!(
            matches!(
                handle.next().await,
                Some(Ok(GenerationEvent::TextDelta { text })) if text == "好"
            ),
            "第二条事件原样透传"
        );

        let reply = handle
            .finish()
            .await
            .expect("脚本没有错误，finish 交出完整回复");
        assert_eq!(
            reply,
            AssistantReply {
                text: "你好".to_string(),
                thinking: "想一想".to_string(),
                thinking_signature: Some("sig-1".to_string()),
                tool_calls: vec![
                    ToolCall {
                        id: "c1".into(),
                        name: "read_file".into(),
                        arguments: "{\"path\":\"a.rs\"}".into(),
                    },
                    ToolCall {
                        id: "c2".into(),
                        name: "grep".into(),
                        arguments: "{}".into(),
                    },
                ],
                usage: Some(usage),
            }
        );
    }

    /// 流中途出错：finish 把错误原样透传，不假装拼出了回复
    #[tokio::test]
    async fn finish_propagates_a_mid_stream_error() {
        let script = vec![
            Ok(GenerationEvent::TextDelta {
                text: "半截".into(),
            }),
            Err(ProviderError::StreamParse("连接被重置".into())),
            Ok(GenerationEvent::TextDelta {
                text: "不该被读到".into(),
            }),
        ];
        let result = GenerationStream::new(Box::pin(stream::iter(script)))
            .finish()
            .await;
        assert!(
            matches!(result.as_ref(), Err(ProviderError::StreamParse(message)) if message == "连接被重置"),
            "错误要原样透传：{result:?}"
        );
    }
}
