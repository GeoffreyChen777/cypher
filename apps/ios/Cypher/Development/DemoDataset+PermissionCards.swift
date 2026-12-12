// The demo's open permission prompts carry the policy's card
// (docs/design/permission-card.md, formal layout of
// docs/development/permission-card-2.md): the payloads below are exactly what
// `pi-runtime/policy/card.ts` builds from the facts named in each comment, so
// the demo shows the card as a Runtime sends it; their questions stay the
// plain text an older Runtime sends, which the card replaces on screen.

import Foundation

extension DemoDataset {
    /// The composer's demo: `ssh deploy@web …` outside the sandbox, the
    /// reviewing model's note (concern `other-target`), the agent's purpose.
    static let sshStatusCard = card(
        #"""
        {
          "version": 1,
          "lang": "en",
          "category": "outside-sandbox",
          "review": "asked",
          "concern": "other-target",
          "text": {
            "en": {
              "risk": "Run outside sandbox",
              "title": [
                {
                  "text": "Run "
                },
                {
                  "text": "ssh",
                  "code": true
                },
                {
                  "text": " outside the sandbox"
                }
              ],
              "why": [
                {
                  "text": "Approval required: ",
                  "label": true
                },
                {
                  "text": "The reviewing model flagged it: its target differs from the one you named."
                }
              ],
              "relation": [
                [
                  {
                    "text": "Requested by: ",
                    "label": true
                  },
                  {
                    "text": "Pi · claude-opus-5-5"
                  }
                ],
                [
                  {
                    "text": "Target: ",
                    "label": true
                  },
                  {
                    "text": "web",
                    "code": true
                  },
                  {
                    "text": " · network host"
                  }
                ],
                [
                  {
                    "text": "Purpose: ",
                    "label": true
                  },
                  {
                    "text": "Check the app on the server web"
                  },
                  {
                    "text": " (stated by the agent)",
                    "label": true
                  }
                ],
                [
                  {
                    "text": "Effect: ",
                    "label": true
                  },
                  {
                    "text": "Runs with your account's files, keys and network"
                  }
                ],
                [
                  {
                    "text": "Reversibility: ",
                    "label": true
                  },
                  {
                    "text": "Depends on the command (see Details)"
                  }
                ]
              ],
              "fold": [
                {
                  "text": "Details"
                }
              ],
              "heading": "Permission request",
              "bodyLabel": "Command",
              "more": [
                [
                  {
                    "text": "Working directory: ",
                    "label": true
                  },
                  {
                    "text": "~/Developer/app",
                    "code": true
                  }
                ],
                [
                  {
                    "text": "Lasting approval: ",
                    "label": true
                  },
                  {
                    "text": "“Always allow” allows "
                  },
                  {
                    "text": "ssh deploy@web …",
                    "code": true
                  },
                  {
                    "text": " everywhere, from now on"
                  }
                ],
                [
                  {
                    "text": "Reviewer note: ",
                    "label": true
                  },
                  {
                    "text": "This reaches the server web with your SSH key; your words ask about web's health, not to log in."
                  }
                ]
              ]
            },
            "zh": {
              "risk": "沙盒外运行",
              "title": [
                {
                  "text": "在沙盒外运行 "
                },
                {
                  "text": "ssh",
                  "code": true
                }
              ],
              "why": [
                {
                  "text": "需确认原因：",
                  "label": true
                },
                {
                  "text": "审核模型指出：其对象与你指定的不同。"
                }
              ],
              "relation": [
                [
                  {
                    "text": "请求方：",
                    "label": true
                  },
                  {
                    "text": "Pi · claude-opus-5-5"
                  }
                ],
                [
                  {
                    "text": "对象：",
                    "label": true
                  },
                  {
                    "text": "web",
                    "code": true
                  },
                  {
                    "text": " · 网络主机"
                  }
                ],
                [
                  {
                    "text": "用途：",
                    "label": true
                  },
                  {
                    "text": "Check the app on the server web"
                  },
                  {
                    "text": "（agent 说明）",
                    "label": true
                  }
                ],
                [
                  {
                    "text": "影响：",
                    "label": true
                  },
                  {
                    "text": "以你的账户运行，可访问你的文件、密钥和网络"
                  }
                ],
                [
                  {
                    "text": "可撤销性：",
                    "label": true
                  },
                  {
                    "text": "取决于命令（见详情）"
                  }
                ]
              ],
              "fold": [
                {
                  "text": "详情"
                }
              ],
              "heading": "权限请求",
              "bodyLabel": "命令",
              "more": [
                [
                  {
                    "text": "工作目录：",
                    "label": true
                  },
                  {
                    "text": "~/Developer/app",
                    "code": true
                  }
                ],
                [
                  {
                    "text": "持续授权：",
                    "label": true
                  },
                  {
                    "text": "选择“Always allow”将此后在所有位置允许 "
                  },
                  {
                    "text": "ssh deploy@web …",
                    "code": true
                  }
                ],
                [
                  {
                    "text": "审核模型意见：",
                    "label": true
                  },
                  {
                    "text": "This reaches the server web with your SSH key; your words ask about web's health, not to log in."
                  }
                ]
              ]
            }
          },
          "targets": [
            {
              "kind": "host",
              "value": "web",
              "mark": "outside-host"
            }
          ],
          "details": {
            "body": [
              {
                "text": "ssh deploy@"
              },
              {
                "text": "web",
                "mark": "outside-host"
              },
              {
                "text": " 'systemctl status app --no-pager'"
              }
            ]
          },
          "purpose": "Check the app on the server web",
          "owner": {
            "quote": "Is the app on web healthy?",
            "source": "typed",
            "match": "unknown"
          },
          "judgeNote": "This reaches the server web with your SSH key; your words ask about web's health, not to log in.",
          "lasting": {
            "option": "Always allow",
            "scope": "always",
            "patterns": [
              "ssh deploy@web …"
            ]
          }
        }
        """#)

    /// The Needs you demo: npm refreshing the lockfile outside the sandbox,
    /// held by the owner's "Ask me" setting (a floor: the warning tone).
    static let npmRegistryCard = card(
        #"""
        {
          "version": 1,
          "lang": "en",
          "category": "outside-sandbox",
          "floor": "owner-rule",
          "text": {
            "en": {
              "risk": "Run outside sandbox",
              "title": [
                {
                  "text": "Install npm dependencies (network access)"
                }
              ],
              "why": [
                {
                  "text": "Approval required: ",
                  "label": true
                },
                {
                  "text": "A rule you set requires confirmation for this kind of request."
                }
              ],
              "relation": [
                [
                  {
                    "text": "Requested by: ",
                    "label": true
                  },
                  {
                    "text": "Pi · claude-opus-5-5"
                  }
                ],
                [
                  {
                    "text": "Target: ",
                    "label": true
                  },
                  {
                    "text": "registry.npmjs.org",
                    "code": true
                  },
                  {
                    "text": " · network host"
                  }
                ],
                [
                  {
                    "text": "Purpose: ",
                    "label": true
                  },
                  {
                    "text": "Refresh the lockfile from the public registry"
                  },
                  {
                    "text": " (stated by the agent)",
                    "label": true
                  }
                ],
                [
                  {
                    "text": "Effect: ",
                    "label": true
                  },
                  {
                    "text": "Downloads packages and updates the project's dependency folder and lock file"
                  }
                ],
                [
                  {
                    "text": "Reversibility: ",
                    "label": true
                  },
                  {
                    "text": "Recoverable (remove the installed packages and restore the lock file)"
                  }
                ]
              ],
              "fold": [
                {
                  "text": "Details"
                }
              ],
              "heading": "Permission request",
              "bodyLabel": "Command",
              "more": [
                [
                  {
                    "text": "Working directory: ",
                    "label": true
                  },
                  {
                    "text": "~/Developer/webapp",
                    "code": true
                  }
                ],
                [
                  {
                    "text": "Lasting approval: ",
                    "label": true
                  },
                  {
                    "text": "“Always allow” allows "
                  },
                  {
                    "text": "npm install …",
                    "code": true
                  },
                  {
                    "text": " everywhere, from now on"
                  }
                ]
              ]
            },
            "zh": {
              "risk": "沙盒外运行",
              "title": [
                {
                  "text": "安装 npm 依赖（需网络访问）"
                }
              ],
              "why": [
                {
                  "text": "需确认原因：",
                  "label": true
                },
                {
                  "text": "你设置的规则要求此类请求须经确认。"
                }
              ],
              "relation": [
                [
                  {
                    "text": "请求方：",
                    "label": true
                  },
                  {
                    "text": "Pi · claude-opus-5-5"
                  }
                ],
                [
                  {
                    "text": "对象：",
                    "label": true
                  },
                  {
                    "text": "registry.npmjs.org",
                    "code": true
                  },
                  {
                    "text": " · 网络主机"
                  }
                ],
                [
                  {
                    "text": "用途：",
                    "label": true
                  },
                  {
                    "text": "Refresh the lockfile from the public registry"
                  },
                  {
                    "text": "（agent 说明）",
                    "label": true
                  }
                ],
                [
                  {
                    "text": "影响：",
                    "label": true
                  },
                  {
                    "text": "下载软件包，并更新项目的依赖目录和锁文件"
                  }
                ],
                [
                  {
                    "text": "可撤销性：",
                    "label": true
                  },
                  {
                    "text": "可恢复（删除已安装的软件包并恢复锁文件）"
                  }
                ]
              ],
              "fold": [
                {
                  "text": "详情"
                }
              ],
              "heading": "权限请求",
              "bodyLabel": "命令",
              "more": [
                [
                  {
                    "text": "工作目录：",
                    "label": true
                  },
                  {
                    "text": "~/Developer/webapp",
                    "code": true
                  }
                ],
                [
                  {
                    "text": "持续授权：",
                    "label": true
                  },
                  {
                    "text": "选择“Always allow”将此后在所有位置允许 "
                  },
                  {
                    "text": "npm install …",
                    "code": true
                  }
                ]
              ]
            }
          },
          "targets": [
            {
              "kind": "host",
              "value": "registry.npmjs.org",
              "mark": "outside-host"
            }
          ],
          "details": {
            "body": [
              {
                "text": "npm install --package-lock-only --registry https://"
              },
              {
                "text": "registry.npmjs.org",
                "mark": "outside-host"
              }
            ]
          },
          "purpose": "Refresh the lockfile from the public registry",
          "owner": {
            "quote": "Refresh the webapp's lockfile, then run the build.",
            "source": "typed",
            "match": "covered"
          },
          "lasting": {
            "option": "Always allow",
            "scope": "always",
            "patterns": [
              "npm install …"
            ]
          }
        }
        """#)

    private static func card(_ json: String) -> PermissionCard {
        // A literal this file owns: it always decodes (PermissionCardVectorTests checks the demo's cards).
        try! JSONDecoder().decode(PermissionCard.self, from: Data(json.utf8))
    }
}
