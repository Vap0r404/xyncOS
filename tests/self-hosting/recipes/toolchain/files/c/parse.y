%{
#include <stdio.h>
int yylex(void);
typedef struct yy_buffer_state *YY_BUFFER_STATE;
YY_BUFFER_STATE yy_scan_string(const char *text);
static void yyerror(const char *message) { fprintf(stderr, "%s\n", message); }
%}
%token NUMBER
%left '+'
%left '*'
%%
start: value { printf("hello from C %d\n", $1); };
value: NUMBER | value '+' value { $$ = $1 + $3; } | value '*' value { $$ = $1 * $3; };
%%
int main(void) {
    yy_scan_string("2+4*10");
    return yyparse();
}
